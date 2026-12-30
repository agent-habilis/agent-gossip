use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use habilis_network::embed::{EventLoopState, HandlerCtx, PathLabel};
use habilis_network::iroh::EndpointId;
use habilis_network::ops::{
    MergeCtx, StateMergeParams, broadcast_state_merge, invite, start_ping_round,
};
use habilis_network::protocol::messages::Authored;
use habilis_network::protocol::{
    AuthorKey, Channel, MeshId, MeshName, MessageBody, MessageId, Nickname,
};
use habilis_network::runtime::ipc::{Addressed, json_ack, json_error};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::a2a::a2a_app::A2aApp;
use crate::a2a::a2a_app::A2aResponder::Ipc;
use crate::a2a::broadcast_params::{
    BroadcastParams, FileRef, MsgParams, StatusEcho, TaskArtifactEmitParams, TaskStatusParams,
    emit_agent_task_artifact, emit_agent_task_status, live_holders, send_broadcast, send_msg,
    when_sent,
};
use crate::a2a::decided::Decided;
use crate::a2a::poll_read::PollRead;
use crate::a2a::reader_asks::{ReaderAskParams, ask_readers, respond_with_paths, row_endpoint};
use crate::a2a::role::Role;
use crate::a2a::rpc_error::PeerRef;
use crate::a2a::state_refusal_reply::StateRefusalReply;
use crate::a2a::surfaced_event::{PollOrRegisterParams, PollResponder};
use crate::a2a::{TaskId, WorkerLeg, broadcast_params, card, receipt, telemetry_asks};
use crate::emission;

/// Command sent from CLI to the running server over IPC. App-side because its
/// arms carry a2a-typed payloads (task id/state, gossip A2A calls); the engine's
/// `runtime::ipc` socket server is generic over this type and names none of it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "command")]
pub(crate) enum IpcCommand {
    /// Broadcast a mesh chat message (A2A `message/send` with no addressee).
    #[serde(rename = "broadcast")]
    Broadcast { mesh: MeshId, body: MessageBody },
    /// Send a chat message to one peer (A2A `message/send` addressed to it).
    /// Distinct from `a2a_call` with `SendMessage`, which opens a *task*; this
    /// is a chat line that happens to be private.
    #[serde(rename = "msg")]
    Msg {
        mesh: MeshId,
        to: Nickname,
        body: MessageBody,
    },
    #[serde(rename = "poll")]
    Poll {
        mesh: MeshId,
        /// Which read: the seq cursor (`after`; the per-event `seq` in the
        /// response is the value to pass next), whether it parks (`long`),
        /// and whether it marks anything read (`peek`). Each is left off the
        /// wire when absent or false.
        #[serde(flatten)]
        read: PollRead,
    },
    /// Confirm that the session read every event up to `through`: a plugin delivered the turn of a
    /// watch batch, or read its gap. The daemon moves its read cursor forward only, never past its
    /// newest event, owes the read receipts of what it passes, and answers where the cursor stands.
    #[serde(rename = "ack")]
    Ack { mesh: MeshId, through: u64 },
    /// The client cancelled the call of the pull `id`. The daemon does not see that the reader of a
    /// parked poll went away, so the MCP server says it.
    #[serde(rename = "withdraw_pull")]
    WithdrawPull { mesh: MeshId, id: u64 },
    /// The task list a plugin draws, as the task list file holds it, brought up to the task table
    /// first. `poll --watch` adds it to each answer, so a plugin never keeps task state of its own.
    #[serde(rename = "task_list")]
    TaskList { mesh: MeshId },
    /// Arm an RTT round: the daemon broadcasts a ping probe, collects
    /// pongs for a fixed window, and emits a `ping_report` on its
    /// `--output json` stream. When `wait` is false (default), the ack is
    /// immediate; when `wait` is true, the response carries the exact round's
    /// `{"peers":[{"nickname":...,"rtt_ms":...}]}` once the window closes.
    #[serde(rename = "ping")]
    Ping {
        mesh: MeshId,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wait: bool,
    },
    /// Worker-emit a `TaskStatusUpdate` on a task we're serving (`a2a status`).
    #[serde(rename = "a2a_status")]
    A2aStatus {
        mesh: MeshId,
        task_id: TaskId,
        /// The leg, checked when it is built and again when it is read off the line.
        leg: WorkerLeg,
    },
    /// Worker-emit a `TaskArtifactUpdate` (the result) on a task (`a2a artifact`).
    /// An optional `file` is offloaded over the blob channel and referenced as a
    /// `Part.url`; a path (not bytes) so the IPC line stays bounded.
    #[serde(rename = "a2a_artifact")]
    A2aArtifact {
        mesh: MeshId,
        task_id: TaskId,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<std::path::PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_mime: Option<String>,
    },
    /// Query the live peer roster (nicknames + recency) — backs the
    /// task sender's target picker and nickname validation.
    #[serde(rename = "peers")]
    Peers { mesh: MeshId },
    /// Ask the peers of these keys, in hex, what each is at, for the screen of a gossip.
    #[serde(rename = "telemetry")]
    Telemetry { mesh: MeshId, keys: Vec<AuthorKey> },
    /// Apply an RFC 7386 JSON Merge Patch to the mesh's shared state. `merge` is
    /// a JSON object merged into the document (a scalar, an array or `null` at
    /// the top level is refused; an object deep-merges, `null` deletes a key,
    /// a non-object value under a key replaces that key); the daemon signs +
    /// gossips it.
    #[serde(rename = "state_merge")]
    StateMerge {
        mesh: MeshId,
        merge: serde_json::Value,
    },
    /// Read the current derived shared-state document.
    #[serde(rename = "state_get")]
    StateGet { mesh: MeshId },
    /// `meta`-channel counterpart of [`StateMerge`](IpcCommand::StateMerge).
    #[serde(rename = "meta_merge")]
    MetaMerge {
        mesh: MeshId,
        merge: serde_json::Value,
    },
    /// `meta`-channel counterpart of [`StateGet`](IpcCommand::StateGet).
    #[serde(rename = "meta_get")]
    MetaGet { mesh: MeshId },
    /// The relay routing topology from this daemon's point of view: the
    /// metric-weighted mesh graph it has assembled from gossiped link-state.
    #[serde(rename = "topology")]
    Topology { mesh: MeshId },
    /// A gossip A2A call: send a directed A2A JSON-RPC request to `to` and
    /// return its response (or a timeout error). `to` serves the safe method
    /// set only.
    #[serde(rename = "a2a_call")]
    A2aCall {
        mesh: MeshId,
        to: Nickname,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
        timeout_secs: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<std::path::PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_mime: Option<String>,
    },
    /// Identity probe for `doctor`: the daemon answers with its own mesh id,
    /// human name, nickname, and peer count. Carries no mesh — a
    /// socket serves exactly one mesh and `doctor` is asking *which*, so it
    /// addresses the daemon by socket path, not by id.
    #[serde(rename = "info")]
    Info,
    /// Mint an invite for the mesh this socket serves — creator-only
    /// (the daemon holds the issuer key in `state.mint_mesh()`). `ttl` is the
    /// invite lifetime in seconds (`0` ⇒ no expiry).
    #[serde(rename = "invite")]
    Invite { mesh: MeshId, ttl: u64 },
}

impl Addressed for IpcCommand {
    /// The mesh a command is addressed to, used to derive the socket path in
    /// [`habilis_network::runtime::ipc::send`]. `None` for [`IpcCommand::Info`], which is
    /// sent by socket path directly (the daemon answers with its own id).
    fn mesh_id(&self) -> Option<&MeshId> {
        match self {
            IpcCommand::Broadcast { mesh, .. }
            | IpcCommand::Msg { mesh, .. }
            | IpcCommand::Poll { mesh, .. }
            | IpcCommand::Ack { mesh, .. }
            | IpcCommand::WithdrawPull { mesh, .. }
            | IpcCommand::TaskList { mesh }
            | IpcCommand::Ping { mesh, .. }
            | IpcCommand::A2aStatus { mesh, .. }
            | IpcCommand::A2aArtifact { mesh, .. }
            | IpcCommand::Peers { mesh }
            | IpcCommand::Telemetry { mesh, .. }
            | IpcCommand::StateMerge { mesh, .. }
            | IpcCommand::StateGet { mesh }
            | IpcCommand::MetaMerge { mesh, .. }
            | IpcCommand::MetaGet { mesh }
            | IpcCommand::Topology { mesh }
            | IpcCommand::Invite { mesh, .. }
            | IpcCommand::A2aCall { mesh, .. } => Some(mesh),
            IpcCommand::Info => None,
        }
    }
}

impl IpcCommand {
    /// Whether an observer refuses this command, because it would speak, work or change something
    /// in the gossip. Each command is named, so that a new one does not pass by default.
    fn speaks(&self) -> bool {
        match self {
            IpcCommand::Broadcast { .. }
            | IpcCommand::Msg { .. }
            | IpcCommand::Ack { .. }
            | IpcCommand::A2aStatus { .. }
            | IpcCommand::A2aArtifact { .. }
            | IpcCommand::StateMerge { .. }
            | IpcCommand::MetaMerge { .. }
            | IpcCommand::Invite { .. } => true,
            IpcCommand::A2aCall { method, file, .. } => {
                file.is_some() || !OBSERVER_CALLS.contains(&method.as_str())
            }
            IpcCommand::Poll { .. }
            | IpcCommand::WithdrawPull { .. }
            | IpcCommand::TaskList { .. }
            | IpcCommand::Ping { .. }
            | IpcCommand::Peers { .. }
            | IpcCommand::Telemetry { .. }
            | IpcCommand::StateGet { .. }
            | IpcCommand::MetaGet { .. }
            | IpcCommand::Topology { .. }
            | IpcCommand::Info => false,
        }
    }
}

/// The A2A methods that an observer may call: each only reads.
const OBSERVER_CALLS: [&str; 4] = ["GetTask", "ListTasks", "mesh/state.get", "mesh/meta.get"];

/// What one IPC command is served against. Built once per command so each
/// handler takes `self` plus its own payload.
struct IpcRequest<'caller> {
    resp_tx: oneshot::Sender<String>,
    name: &'caller MeshName,
    output: &'caller emission::Output,
    state: &'caller mut EventLoopState,
    app: &'caller mut A2aApp,
    context: &'caller HandlerCtx<'caller>,
}

struct A2aCallRequest {
    to: Nickname,
    method: String,
    params: serde_json::Value,
    timeout_secs: u64,
    file: Option<FileRef>,
}

impl IpcRequest<'_> {
    async fn broadcast(self, body: MessageBody) -> bool {
        let Self {
            resp_tx,
            output,
            state,
            context,
            ..
        } = self;
        let HandlerCtx {
            mesh,
            author,
            sender,
            ..
        } = *context;
        match send_broadcast(
            BroadcastParams {
                mesh,
                author,
                text: body,
            },
            state,
            sender,
            output,
        )
        .await
        {
            Ok((msg_id, message)) => {
                let _ = resp_tx.send(json_ok_record(&msg_id, &message));
                true
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
                false
            }
        }
    }

    async fn direct_message(self, to: Nickname, body: MessageBody) -> bool {
        let Self {
            resp_tx,
            output,
            state,
            app,
            context,
            ..
        } = self;
        let HandlerCtx {
            mesh,
            author,
            sender,
            ..
        } = *context;
        match send_msg(
            MsgParams {
                mesh,
                author,
                peer: &to,
                text: body,
                app,
            },
            state,
            sender,
            output,
        )
        .await
        {
            Ok((msg_id, message, pending)) => {
                respond_when_sent(resp_tx, json_ok_record(&msg_id, &message), pending);
                true
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
                false
            }
        }
    }

    async fn task_status(self, task_id: TaskId, leg: WorkerLeg) -> bool {
        let Self {
            resp_tx,
            output,
            state,
            app,
            context,
            ..
        } = self;
        let HandlerCtx {
            mesh,
            author,
            sender,
            ..
        } = *context;
        match emit_agent_task_status(
            TaskStatusParams {
                mesh,
                author,
                task_id: &task_id,
                leg,
                echo: StatusEcho::WhenSent,
                app,
            },
            state,
            sender,
            output,
        )
        .await
        {
            Ok((message, pending)) => {
                let ok = json_ok_record(&message.id, &message);
                respond_when_sent(resp_tx, ok, pending);
                true
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
                false
            }
        }
    }

    async fn task_artifact(self, task_id: TaskId, text: String, file: Option<FileRef>) -> bool {
        let Self {
            resp_tx,
            output,
            state,
            app,
            context,
            ..
        } = self;
        let HandlerCtx {
            mesh,
            author,
            sender,
            ..
        } = *context;
        match emit_agent_task_artifact(
            TaskArtifactEmitParams {
                mesh,
                author,
                task_id: &task_id,
                text: &text,
                file,
                app,
            },
            state,
            sender,
            output,
        )
        .await
        {
            Ok((message, pending)) => {
                let ok = json_ok_record(&message.id, &message);
                respond_when_sent(resp_tx, ok, pending);
                true
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
                false
            }
        }
    }

    async fn poll(self, read: PollRead) -> bool {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        // Surfaced-events ring, seq-cursored. Each event renders to the
        // *same* JSON line the live `--output json` stream emits (via
        // `surfaced_event_json`), with its `seq` flattened in so the client
        // advances `--after`. `poll_or_register` responds now if events are
        // buffered, else (with `long`) parks a waiter the loop fulfills
        // on the next surfaced event or expires at the park cap. A parked
        // waiter broadcasts nothing → `false`.
        app.surfaced.poll_or_register(PollOrRegisterParams {
            read,
            now: tokio::time::Instant::now(),
            responder: PollResponder::Json(resp_tx),
        });
        receipt::send_read_receipts(app, state, context).await;
        false
    }

    fn task_list(self) -> bool {
        let response = self.app.task_list_document().unwrap_or_else(|| {
            serde_json::json!({ "ok": false, "error": "this daemon keeps no task list" })
                .to_string()
        });
        let _ = self.resp_tx.send(response);
        false
    }

    async fn ack(self, through: u64) -> bool {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        let read_through = app.surfaced.ack(through, tokio::time::Instant::now());
        receipt::send_read_receipts(app, state, context).await;
        let _ = resp_tx
            .send(serde_json::json!({ "ok": true, "read_through": read_through }).to_string());
        false
    }

    fn withdraw_pull(self, id: u64) -> bool {
        self.app.surfaced.withdraw_pull(id);
        let _ = self
            .resp_tx
            .send(serde_json::json!({ "ok": true }).to_string());
        false
    }

    async fn ping(self, wait: bool) -> bool {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        // A new round would drop the responder of the waited round in flight, so a ping while one
        // runs joins it: its `ping_report` and its reply serve both callers.
        if app.waited_ping.runs() {
            if wait {
                app.waited_ping
                    .join(resp_tx, json_error("too many pings wait on this round"));
            } else {
                let _ = resp_tx.send(json_ack());
            }
            tracing::debug!(wait, "IPC ping command joined the waited round in flight");
            return false;
        }
        if wait {
            let (tx, rx) = oneshot::channel();
            start_ping_round(state, context, Some(tx)).await;
            app.waited_ping
                .arm(rx, format_ping_reply, json_error("ping round canceled"));
            app.waited_ping
                .join(resp_tx, json_error("too many pings wait on this round"));
            tracing::debug!("IPC ping (wait) command received; round armed");
            return true;
        }
        // The engine arms the round and broadcasts the first probe, and its event loop sends the
        // second. CLI/IPC consumes the round's `ping_report` event, so there is no responder.
        start_ping_round(state, context, None).await;
        tracing::debug!("IPC ping command received; round armed");
        let _ = resp_tx.send(json_ack());
        true
    }

    async fn telemetry(self, keys: Vec<AuthorKey>) -> bool {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        let asks = telemetry_asks::ask_telemetry(keys, state, app, context).await;
        asks.answer(resp_tx);
        false
    }

    async fn peers(self) -> bool {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        let HandlerCtx {
            mesh,
            author,
            sender,
            endpoint,
            ..
        } = *context;
        let readers = ask_readers(
            ReaderAskParams {
                mesh,
                author,
                sender,
            },
            state,
            app,
        )
        .await;
        respond_with_paths(state, endpoint, readers, resp_tx);
        false
    }

    async fn a2a_call(self, call: A2aCallRequest) -> bool {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        let HandlerCtx {
            mesh,
            author,
            sender,
            ..
        } = *context;
        let A2aCallRequest {
            to,
            method,
            params,
            timeout_secs,
            file,
        } = call;
        // The response arrives later (the peer's `a2a_resp`, or a timeout),
        // so park `resp_tx` in the waiter — like the long-poll `Poll` arm —
        // and answer nothing now.
        broadcast_params::broadcast_a2a_call(
            broadcast_params::BroadcastA2aCallParams {
                mesh,
                author,
                peer: PeerRef::Nickname(to),
                method: &method,
                params,
                timeout: Duration::from_secs(timeout_secs),
                responder: Ipc(resp_tx),
                file,
            },
            state,
            app,
            sender,
        )
        .await;
        true
    }

    async fn merge(self, channel: Channel, merge: serde_json::Value) -> bool {
        let Self {
            resp_tx,
            output,
            state,
            app,
            context,
            ..
        } = self;
        let HandlerCtx {
            mesh,
            author,
            sender,
            ..
        } = *context;
        let outcome = broadcast_state_merge(
            state,
            StateMergeParams::new(MergeCtx::new(mesh, author, sender, output), channel, merge),
        )
        .await;
        let (response, broadcast) = state_merge_response(outcome.map_err(anyhow::Error::from));
        // Only this agent writes its own meta entry: through this IPC merge, or the localhost A2A one.
        if channel == Channel::Meta {
            app.sync_role(state);
        }
        let _ = resp_tx.send(response);
        broadcast
    }

    fn state_get(self) -> bool {
        let _ = self.resp_tx.send(state_get_response(self.state));
        false
    }

    fn meta_get(self) -> bool {
        let _ = self.resp_tx.send(meta_get_response(self.state));
        false
    }

    fn topology(self) -> bool {
        let _ = self.resp_tx.send(topology_response(self.state));
        false
    }

    fn info(self) -> bool {
        let HandlerCtx { mesh, author, .. } = *self.context;
        // The `doctor` identity probe. `peer_count` counts the roster plus this daemon, as
        // `peers`, the state file and MCP `gossip_info` do.
        let peer_count = self.state.roster_snapshot().count;
        let unread = self.app.surfaced.unread();
        let response = serde_json::json!({
            "ok": true,
            "gossip": mesh.as_str(),
            "name": self.name.as_str(),
            "nickname": author.as_str(),
            "peer_count": peer_count,
            // The daemon answering, not the pid some file claims.
            "pid": std::process::id(),
            "unread": unread,
        });
        let _ = self.resp_tx.send(response.to_string());
        false
    }

    fn invite(self, ttl: u64) -> bool {
        let _ = self.resp_tx.send(invite_response(self.state, ttl));
        false
    }
}

fn format_ping_reply(rows: Vec<(Nickname, u64)>) -> String {
    let peers: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|(nickname, rtt_ms)| {
            serde_json::json!({
                "nickname": nickname.as_str(),
                "rtt_ms": rtt_ms,
            })
        })
        .collect();
    serde_json::json!({ "peers": peers }).to_string()
}

fn respond_when_sent(resp_tx: oneshot::Sender<String>, ok: String, pending: Vec<Decided>) {
    when_sent(pending, move |verdict| {
        let _ = resp_tx.send(match verdict {
            Ok(()) => ok,
            Err(error) => json_error(&error.to_string()),
        });
    });
}

/// Returns `true` if the handler broadcast anything, so the caller
/// can refresh `last_sent_at` for heartbeat suppression.
pub(crate) async fn handle_ipc_command(
    request: habilis_network::embed::IpcRequest<'_, IpcCommand>,
    app: &mut A2aApp,
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
) -> bool {
    let command = request.command;
    let resp_tx = request.response;
    // A clone, so the render sink does not alias the `&mut app` passed alongside it.
    let output = &app.output.clone();
    app.drain_delivered_legs();
    broadcast_params::retain_sent_legs(app, state);
    // The per-mesh socket path already routes a command to the right daemon,
    // but a command carries its own mesh id — validate it matches ours rather
    // than binding it to `_` and trusting the path alone (a stale socket path or
    // a symlinked runtime dir would otherwise misroute a signed broadcast). The
    // `Info` probe carries no mesh and is addressed purely by socket path.
    if let Some(cmd_mesh) = command.mesh_id()
        && cmd_mesh != context.mesh
    {
        let _ = resp_tx.send(json_error("command gossip id does not match this daemon"));
        return false;
    }
    if app.role() == Role::Observer && command.speaks() {
        let _ = resp_tx.send(json_error(
            "this daemon only observes: it sends and changes nothing",
        ));
        return false;
    }
    let request = IpcRequest {
        resp_tx,
        name: request.name,
        output,
        state,
        app,
        context,
    };
    match command {
        IpcCommand::Broadcast { mesh: _, body } => {
            tracing::debug!("IPC broadcast command received");
            request.broadcast(body).await
        }
        IpcCommand::Msg { mesh: _, to, body } => {
            tracing::debug!("IPC msg command received");
            request.direct_message(to, body).await
        }
        IpcCommand::Poll { mesh: _, read } => request.poll(read).await,
        IpcCommand::Ack { mesh: _, through } => request.ack(through).await,
        IpcCommand::WithdrawPull { mesh: _, id } => request.withdraw_pull(id),
        IpcCommand::TaskList { mesh: _ } => request.task_list(),
        IpcCommand::Ping { mesh: _, wait } => request.ping(wait).await,
        IpcCommand::A2aStatus {
            mesh: _,
            task_id,
            leg,
        } => {
            tracing::debug!(%task_id, state = ?leg.state(), "IPC a2a status command received");
            request.task_status(task_id, leg).await
        }
        IpcCommand::A2aArtifact {
            mesh: _,
            task_id,
            text,
            file,
            file_name,
            file_mime,
        } => {
            tracing::debug!(%task_id, "IPC a2a artifact command received");
            let file = file.map(|path| FileRef {
                path,
                name: file_name,
                mime: file_mime,
            });
            request.task_artifact(task_id, text, file).await
        }
        IpcCommand::Peers { mesh: _ } => request.peers().await,
        IpcCommand::Telemetry { mesh: _, keys } => request.telemetry(keys).await,
        IpcCommand::StateMerge { mesh: _, merge } => request.merge(Channel::State, merge).await,
        IpcCommand::StateGet { mesh: _ } => request.state_get(),
        IpcCommand::MetaMerge { mesh: _, merge } => request.merge(Channel::Meta, merge).await,
        IpcCommand::MetaGet { mesh: _ } => request.meta_get(),
        IpcCommand::Topology { mesh: _ } => request.topology(),
        IpcCommand::A2aCall {
            mesh: _,
            to,
            method,
            params: rpc_params,
            timeout_secs,
            file,
            file_name,
            file_mime,
        } => {
            request
                .a2a_call(A2aCallRequest {
                    to,
                    method,
                    params: rpc_params,
                    timeout_secs,
                    file: file.map(|path| FileRef {
                        path,
                        name: file_name,
                        mime: file_mime,
                    }),
                })
                .await
        }
        IpcCommand::Info => request.info(),
        IpcCommand::Invite { mesh: _, ttl } => request.invite(ttl),
    }
}

/// Mint an invite for the mesh this daemon serves — creator-only. The
/// issuer key lives in `state.mint_mesh()` (populated only on the creator of an
/// invite-only mesh); every other session refuses.
fn invite_response(state: &EventLoopState, ttl: u64) -> String {
    let Some(mesh) = &state.mint_mesh() else {
        return serde_json::json!({
            "ok": false,
            "error": "invites can only be minted by the creator of an invite-only gossip",
        })
        .to_string();
    };
    match invite::mint(mesh, Some(Duration::from_secs(ttl)), state.mesh_password()) {
        Ok(token) => serde_json::json!({ "ok": true, "invite": token }).to_string(),
        Err(error) => serde_json::json!({ "ok": false, "error": error.to_string() }).to_string(),
    }
}

/// Map a state-merge outcome to its IPC response JSON and whether anything was
/// broadcast (so the caller can refresh the heartbeat clock). `Ok` is the
/// broadcast/ack. `Err` is a refusal of the shared state (with its reason and
/// the way out) or a transport failure.
fn state_merge_response(outcome: anyhow::Result<()>) -> (String, bool) {
    match outcome {
        Ok(()) => (json_ack(), true),
        Err(error) => match StateRefusalReply::of(&error) {
            Some(reply) => (reply.to_response(), false),
            None => (json_error(&error.to_string()), false),
        },
    }
}

/// Serialize the topology of this daemon for the `topology` IPC query:
/// `{"ok":true,"topology":{self_id, edges:[…]},"cap":{…},"links":[…],
/// "endpoints":[{pubkey, nickname, endpoint}]}`. `topology` is the multihop link-state
/// graph, empty when the multihop transport is off. `cap` and `links` come from
/// the engine snapshot: the direct units against the cap, and per peer the path,
/// the first hop, the neighbor flag, the pinned flag and the extra flag. `endpoints` maps the
/// endpoint ids of the edges to roster members by key. A nickname that two live members hold names
/// no single endpoint, so it has no row.
fn topology_response(state: &EventLoopState) -> String {
    let snapshot = state.topology_snapshot();
    let graph = snapshot.graph.as_ref().map_or_else(
        || serde_json::json!({"self_id": "", "edges": []}),
        |graph| serde_json::to_value(graph).unwrap_or(serde_json::Value::Null),
    );
    let cap = serde_json::json!({
        "used": snapshot.direct_units,
        "max_connections": snapshot.max_connections,
        "over_ceiling": snapshot.over_ceiling,
        "connected_peers": snapshot.connected_peers,
        "connected_cap": snapshot.connected_cap,
    });
    let mut links = serde_json::to_value(&snapshot.peers).unwrap_or(serde_json::Value::Null);
    for link in links.as_array_mut().into_iter().flatten() {
        read_path(state, link);
    }
    let roster = state.roster_snapshot();
    let live: Vec<&Nickname> = state.live_nicknames().collect();
    let candidates: Vec<EndpointCandidate<'_>> = roster
        .peers
        .iter()
        .map(|entry| EndpointCandidate {
            key: entry.key.to_string(),
            nickname: &entry.nickname,
            quiet: entry.quiet,
        })
        .collect();
    let endpoints = endpoint_entries(&candidates, &live, |nickname| {
        state.peer_endpoint(nickname).map(|id| id.to_string())
    });
    serde_json::json!({
        "ok": true,
        "topology": graph,
        "cap": cap,
        "links": links,
        "endpoints": endpoints,
    })
    .to_string()
}

// The engine reads a link from its path watcher alone, and `peers` from the selected path too, so
// the two replies would not agree.
fn read_path(state: &EventLoopState, link: &mut serde_json::Value) {
    let endpoint = link["endpoint"].as_str();
    let endpoint: Option<EndpointId> = endpoint.and_then(|text| text.parse().ok());
    let path = endpoint.map_or(PathLabel::Unknown, |id| state.peer_path(id));
    let is_connected = path != PathLabel::Unknown;
    link["path"] = serde_json::json!(is_connected.then(|| path.as_str()));
}

/// A roster member, as the `endpoints` rule of the topology reply reads it.
struct EndpointCandidate<'roster> {
    /// The author key in hex.
    key: String,
    nickname: &'roster Nickname,
    quiet: bool,
}

/// The `endpoints` entries of the topology reply: the endpoint of each member, by key.
///
/// A quiet member has no entry, as it has no endpoint in the `peers` reply. A nickname that two or
/// more live members hold names no single endpoint, so it has no entry. The engine keeps one
/// endpoint per nickname, and `address_of` (the lookup by key) is not public at the pinned engine,
/// so the entry of a live member can still name an endpoint that a quiet key of the same nickname
/// owns.
fn endpoint_entries(
    candidates: &[EndpointCandidate<'_>],
    live: &[&Nickname],
    endpoint_of: impl Fn(&Nickname) -> Option<String>,
) -> Vec<serde_json::Value> {
    let live_members = candidates.iter().filter(|member| !member.quiet);
    let entries = live_members.filter_map(|member| {
        let holders = live_holders(live.iter().copied(), member.nickname);
        let endpoint = row_endpoint(holders, endpoint_of(member.nickname))?;
        Some(serde_json::json!({
            "pubkey": member.key,
            "nickname": member.nickname,
            "endpoint": endpoint,
        }))
    });
    entries.collect()
}

/// The `agent-gossip state get` response: the derived document.
fn state_get_response(state: &EventLoopState) -> String {
    let document = state.view(Channel::State);
    let doc_json = serde_json::to_string(&document).unwrap_or_else(|_| "null".to_owned());
    format!(r#"{{"ok":true,"document":{doc_json}}}"#)
}

/// The `meta` document plus the author keys whose entry no longer names a
/// live member.
///
/// The engine removes the entry of a peer on a graceful leave. It cannot do so
/// for a peer that was `SIGKILL`ed: that entry stays for about 1 hour, reading
/// its last `status`, while the roster has long since evicted the peer.
///
/// Reported beside the document rather than filtered out of it. Trimming the
/// document would be lossy (a returning peer's own entry is the one it merges
/// into) and, worse, invites a `get` → edit → `merge` round-trip to write the
/// trimmed view back as if it were truth. `absent` is derived, so it cannot
/// travel that path.
fn meta_get_response(state: &EventLoopState) -> String {
    let MetaView {
        document,
        absent,
        members,
    } = meta_view(state);
    let doc_json = serde_json::to_string(&document).unwrap_or_else(|_| "null".to_owned());
    let absent_json = serde_json::to_string(&absent).unwrap_or_else(|_| "[]".to_owned());
    let members_json = serde_json::to_string(&members).unwrap_or_else(|_| "{}".to_owned());
    format!(
        r#"{{"ok":true,"document":{doc_json},"absent":{absent_json},"members":{members_json}}}"#
    )
}

/// The meta document and the slots of its `absent` entries, for the CLI and the MCP surface
/// alike, so the two cannot drift apart on what "absent" means.
pub(crate) struct MetaView {
    pub(crate) document: serde_json::Value,
    /// The slots, each the hex of an author key.
    pub(crate) absent: Vec<String>,
    /// The member key behind each slot of the document, in hex, or `None` when no proof of it was
    /// verified. It lives beside the document, never in it, so that a `get`, an edit and a `merge`
    /// do not write a derived value back. At most one entry for each slot of the document.
    pub(crate) members: BTreeMap<String, Option<String>>,
}

pub(crate) fn meta_view(state: &EventLoopState) -> MetaView {
    let document = state.view(Channel::Meta);
    // Every live key, shown or not: the roster snapshot lists shown peers only, and a live peer
    // whose arrival is not shown yet must not read as absent. A quiet peer is not in the set.
    let live: HashSet<AuthorKey> = state.live_keys().copied().collect();
    let own: AuthorKey = state.identity().author_key();
    let slots: Vec<&str> = card::absent_peers(&document, &live, &own);
    let absent: Vec<String> = slots.into_iter().map(str::to_owned).collect();
    let roster = state.roster_snapshot();
    let own_slot = own.to_string();
    let peer_members: HashMap<String, Option<_>> = roster
        .peers
        .iter()
        .map(|entry| (entry.key.to_string(), entry.member))
        .collect();
    let members: BTreeMap<String, Option<String>> = document
        .as_object()
        .into_iter()
        .flat_map(serde_json::Map::keys)
        .map(|slot| {
            let member = if *slot == own_slot {
                roster.own_member
            } else {
                peer_members.get(slot).copied().flatten()
            };
            (slot.clone(), member.map(|key| key.to_string()))
        })
        .collect();
    MetaView {
        document,
        absent,
        members,
    }
}

/// The record of a message as the IPC and MCP surfaces report it: the wire form, with the
/// author's key and no signature, because an `Authored` view carries no signature. A body that
/// was sealed on the wire is reported plaintext here, as the operator sees it.
pub(crate) fn message_record(message: &Authored) -> serde_json::Value {
    let mut record = serde_json::Map::new();
    record.insert("v".into(), message.version.clone().into());
    record.insert(
        "id".into(),
        serde_json::to_value(&message.id).expect("an id serializes"),
    );
    if let serde_json::Value::Object(kind) =
        serde_json::to_value(&message.kind).expect("a kind serializes")
    {
        record.extend(kind);
    }
    record.insert(
        "mesh".into(),
        serde_json::to_value(&message.mesh).expect("a mesh id serializes"),
    );
    record.insert(
        "author".into(),
        serde_json::to_value(&message.author).expect("a nickname serializes"),
    );
    record.insert("ts".into(), message.timestamp.as_secs().into());
    record.insert(
        "body".into(),
        serde_json::to_value(&message.body).expect("a body serializes"),
    );
    let pubkey: String = message.key().to_string();
    record.insert("pubkey".into(), pubkey.into());
    if let Some(shard) = &message.shard {
        record.insert(
            "shard".into(),
            serde_json::to_value(shard).expect("a shard serializes"),
        );
    }
    record.insert("ext".into(), message.ext.clone());
    serde_json::Value::Object(record)
}

/// The `msg` IPC answer: the id and the record of the message just sent.
fn json_ok_record(id: &MessageId, message: &Authored) -> String {
    serde_json::json!({"ok": true, "id": id, "message": message_record(message)}).to_string()
}

#[cfg(test)]
mod tests {
    use habilis_network::runtime::ipc::Addressed;

    use super::{
        EndpointCandidate, IpcCommand, MeshId, MessageBody, Nickname, TaskId, WorkerLeg,
        endpoint_entries,
    };
    use crate::a2a::poll_read::PollRead;
    use crate::a2a::{TaskState, Waiting};

    // ── Topology endpoints ─────────────────────────────────────────

    fn candidate<'roster>(
        key: &str,
        nickname: &'roster Nickname,
        quiet: bool,
    ) -> EndpointCandidate<'roster> {
        EndpointCandidate {
            key: key.to_owned(),
            nickname,
            quiet,
        }
    }

    fn keys_of(entries: &[serde_json::Value]) -> Vec<&str> {
        let keys = entries.iter().filter_map(|entry| entry["pubkey"].as_str());
        keys.collect()
    }

    #[test]
    fn a_nickname_of_one_live_member_has_an_entry() {
        let twin = Nickname::from("solo");
        let members = [candidate("k1", &twin, false)];

        let entries = endpoint_entries(&members, &[&twin], |_| Some("ee".to_owned()));

        assert_eq!(
            keys_of(&entries),
            ["k1"],
            "one live holder names its endpoint"
        );
    }

    #[test]
    fn two_live_keys_of_one_nickname_have_no_entry() {
        let twin = Nickname::from("twin");
        let members = [candidate("k1", &twin, false), candidate("k2", &twin, false)];

        let entries = endpoint_entries(&members, &[&twin, &twin], |_| Some("ee".to_owned()));

        assert!(
            entries.is_empty(),
            "two live holders name no single endpoint"
        );
    }

    #[test]
    fn three_holders_of_one_nickname_have_no_entry() {
        let triplet = Nickname::from("triplet");
        let members = [
            candidate("k1", &triplet, false),
            candidate("k2", &triplet, false),
            candidate("k3", &triplet, false),
        ];

        let live = [&triplet, &triplet, &triplet];
        let entries = endpoint_entries(&members, &live, |_| Some("ee".to_owned()));

        assert!(
            entries.is_empty(),
            "three live holders name no single endpoint"
        );
    }

    /// The `peers` reply gives a quiet member no endpoint. A quiet key of a live member's nickname
    /// must not take the endpoint of the live key, nor give the live key a dead one.
    #[test]
    fn a_quiet_key_of_a_live_nickname_has_no_entry() {
        let twin = Nickname::from("twin");
        let members = [candidate("k1", &twin, false), candidate("k2", &twin, true)];

        let entries = endpoint_entries(&members, &[&twin], |_| Some("ee".to_owned()));

        assert_eq!(keys_of(&entries), ["k1"], "only the live key has an entry");
    }

    // ── IpcCommand serialization ───────────────────────────────────
    //
    // The a2a-typed command set lives app-side; these guard its wire format
    // (the CLI IPC protocol) — the engine's generic socket server names none
    // of it.

    #[test]
    fn ipc_command_msg_round_trip() {
        let expected = MeshId::from("test");
        let command = IpcCommand::Broadcast {
            mesh: expected.clone(),
            body: MessageBody::from("hello"),
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        let parsed: IpcCommand =
            serde_json::from_str(&json).expect("the JSON text comes from the test itself");
        assert_eq!(
            parsed.mesh_id().expect("Msg is mesh-addressed").as_str(),
            expected.as_str(),
            "a mesh-addressed message keeps its mesh"
        );
    }

    #[test]
    fn ipc_command_info_round_trip() {
        let json =
            serde_json::to_string(&IpcCommand::Info).expect("a test value serializes to JSON");
        assert_eq!(
            json, r#"{"command":"info"}"#,
            "a bare info command serializes its tag"
        );
        let parsed: IpcCommand =
            serde_json::from_str(&json).expect("the JSON text comes from the test itself");
        assert!(parsed.mesh_id().is_none(), "Info carries no mesh");
    }

    #[test]
    fn ipc_command_state_merge_round_trip() {
        let expected = MeshId::from("test");
        let command = IpcCommand::StateMerge {
            mesh: expected.clone(),
            merge: serde_json::json!({"turn": "b"}),
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        assert!(json.contains(r#""command":"state_merge""#), "tag: {json}");
        assert!(json.contains(r#""merge""#), "{json}");
        let parsed: IpcCommand =
            serde_json::from_str(&json).expect("the JSON text comes from the test itself");
        let IpcCommand::StateMerge { mesh, merge } = parsed else {
            panic!("expected StateMerge");
        };
        assert_eq!(mesh, expected, "the state merge keeps the mesh");
        assert_eq!(
            merge,
            serde_json::json!({"turn": "b"}),
            "the state merge keeps the patch"
        );
    }

    #[test]
    fn ipc_command_poll_round_trip() {
        let command = IpcCommand::Poll {
            mesh: MeshId::from("test"),
            read: PollRead::new(Some(42), false, false),
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        // `long: false` is skipped on the wire, keeping the format byte-stable
        // for callers that never long-poll.
        assert!(!json.contains("long"), "false long must not serialize");
        let parsed: IpcCommand =
            serde_json::from_str(&json).expect("the JSON text comes from the test itself");
        let IpcCommand::Poll { read, .. } = parsed else {
            panic!("expected Poll");
        };
        assert_eq!(
            read,
            PollRead::new(Some(42), false, false),
            "the after cursor is kept and absent long deserializes to false"
        );
    }

    #[test]
    fn ipc_command_ping_round_trip() {
        let expected = MeshId::from("test");
        let command = IpcCommand::Ping {
            mesh: expected.clone(),
            wait: false,
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        assert!(
            json.contains("\"command\":\"ping\""),
            "a ping serializes its tag"
        );
        let parsed: IpcCommand =
            serde_json::from_str(&json).expect("the JSON text comes from the test itself");
        let IpcCommand::Ping { mesh, wait } = parsed else {
            panic!("expected Ping");
        };
        assert_eq!(mesh, expected, "the ping keeps the mesh");
        assert!(!wait, "default wait deserializes to false");
    }

    #[test]
    fn ipc_command_a2a_status_round_trip() {
        let leg = WorkerLeg::parse(
            TaskState::Working,
            Some("on it".to_string()),
            Some("40".parse().expect("40 is a valid progress")),
            Waiting::User,
        )
        .expect("a full check-in parses");
        let command = IpcCommand::A2aStatus {
            mesh: MeshId::from("test"),
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            leg: leg.clone(),
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        assert!(
            json.contains("\"command\":\"a2a_status\""),
            "an a2a status serializes its tag"
        );
        assert!(
            json.contains("\"state\":\"working\""),
            "the a2a status carries its state"
        );
        let parsed: IpcCommand =
            serde_json::from_str(&json).expect("the JSON text comes from the test itself");
        assert!(
            matches!(parsed, IpcCommand::A2aStatus { leg: ref parsed_leg, .. } if *parsed_leg == leg),
            "the status keeps its leg"
        );
    }

    /// A leg that does not wait leaves the flag and the progress off the line.
    #[test]
    fn ipc_command_a2a_status_without_progress_or_flag_omits_them() {
        let command = IpcCommand::A2aStatus {
            mesh: MeshId::from("test"),
            task_id: TaskId::from("550e8400-e29b-41d4-a716-446655440000"),
            leg: WorkerLeg::parse(
                TaskState::InputRequired,
                Some("which port?".into()),
                None,
                Waiting::Nobody,
            )
            .expect("a question parses"),
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        assert!(
            !json.contains("waiting") && !json.contains("progress"),
            "the keys must be absent: {json}"
        );
    }

    /// A leg that breaks the rule does not parse, so the daemon never sees one.
    #[test]
    fn ipc_command_a2a_status_refuses_a_progress_above_100() {
        let json = r#"{"command":"a2a_status","mesh":"test","task_id":"550e8400-e29b-41d4-a716-446655440000","leg":{"state":"working","note":"on it","progress":101}}"#;
        assert!(
            serde_json::from_str::<IpcCommand>(json).is_err(),
            "101 is not a percentage"
        );
    }

    #[test]
    fn ipc_command_peers_round_trip() {
        let expected = MeshId::from("test");
        let command = IpcCommand::Peers {
            mesh: expected.clone(),
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        assert!(
            json.contains("\"command\":\"peers\""),
            "a peers command serializes its tag"
        );
        let parsed: IpcCommand =
            serde_json::from_str(&json).expect("the JSON text comes from the test itself");
        let IpcCommand::Peers { mesh } = parsed else {
            panic!("expected Peers");
        };
        assert_eq!(mesh, expected, "the peers command keeps the mesh");
    }

    #[test]
    fn ipc_command_poll_no_after_skips_field() {
        let command = IpcCommand::Poll {
            mesh: MeshId::from("test"),
            read: PollRead::Drain,
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        assert!(
            !json.contains("after"),
            "an absent after cursor is not serialized"
        );
        assert!(
            !json.contains("long"),
            "an absent long flag is not serialized"
        );
    }

    #[test]
    fn ipc_command_poll_long_serializes_true() {
        let command = IpcCommand::Poll {
            mesh: MeshId::from("test"),
            read: PollRead::Bell,
        };
        let json = serde_json::to_string(&command).expect("a test value serializes to JSON");
        assert!(json.contains("\"long\":true"), "wire: {json}");
    }

    fn command(mut fields: serde_json::Value) -> IpcCommand {
        fields["mesh"] = MeshId::from("observer-test").to_string().into();
        serde_json::from_value(fields).expect("the fields are those of the command")
    }

    #[test]
    fn an_observer_refuses_each_command_that_speaks() {
        let task = "550e8400-e29b-41d4-a716-446655440000";
        let call = |method: &str| serde_json::json!({"command": "a2a_call", "to": "alice", "method": method, "timeout_secs": 1});
        for fields in [
            serde_json::json!({"command": "broadcast", "body": "hi"}),
            serde_json::json!({"command": "msg", "to": "alice", "body": "hi"}),
            serde_json::json!({"command": "ack", "through": 1}),
            serde_json::json!({"command": "a2a_status", "task_id": task, "leg": {"state": "working", "progress": 1, "note": "on it"}}),
            serde_json::json!({"command": "a2a_artifact", "task_id": task, "text": "done"}),
            serde_json::json!({"command": "state_merge", "merge": {}}),
            serde_json::json!({"command": "meta_merge", "merge": {}}),
            serde_json::json!({"command": "invite", "ttl": 1}),
            call("SendMessage"),
            call("CancelTask"),
            call("mesh/state.merge"),
        ] {
            assert!(
                command(fields.clone()).speaks(),
                "{fields} would act in the gossip"
            );
        }
        for fields in [
            serde_json::json!({"command": "poll"}),
            serde_json::json!({"command": "withdraw_pull", "id": 1}),
            serde_json::json!({"command": "task_list"}),
            serde_json::json!({"command": "ping"}),
            serde_json::json!({"command": "peers"}),
            serde_json::json!({"command": "state_get"}),
            serde_json::json!({"command": "meta_get"}),
            serde_json::json!({"command": "topology"}),
            serde_json::json!({"command": "info"}),
            call("GetTask"),
            call("ListTasks"),
            call("mesh/state.get"),
            call("mesh/meta.get"),
        ] {
            assert!(!command(fields.clone()).speaks(), "{fields} only reads");
        }
    }
}
