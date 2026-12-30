use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use habilis_network::embed::{EventLoopState, HandlerCtx};
use habilis_network::ops::{
    MergeCtx, StateMergeParams, broadcast_state_merge, invite, start_ping_round,
};
use habilis_network::protocol::messages::Authored;
use habilis_network::protocol::{
    AuthorKey, Channel, MeshId, MeshName, MessageBody, MessageId, Nickname,
};
use habilis_network::runtime::SendError;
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
use crate::a2a::cursor::Cursor;
use crate::a2a::decided::Decided;
use crate::a2a::ipc_frame::{IPC_VERSION, IpcFrame, info_answer, other_version};
use crate::a2a::poll_read::PollRead;
use crate::a2a::reader_asks::{ReaderAskParams, ask_readers, respond_with_paths, row_endpoint};
use crate::a2a::rpc_error::PeerRef;
use crate::a2a::state_refusal_reply::StateRefusalReply;
use crate::a2a::surfaced_event::{PollOrRegisterParams, PollResponder};
use crate::a2a::{TaskId, WorkerLeg, broadcast_params, card, receipt};
use crate::cli::info_response::InfoResponse;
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
        /// Which read: where it starts (`after`; the `cursor` of an event in the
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
    Ack { mesh: MeshId, through: Cursor },
    /// The client cancelled the call of the pull `id`. The daemon does not see that the reader of a
    /// parked poll went away, so the MCP server says it.
    #[serde(rename = "withdraw_pull")]
    WithdrawPull { mesh: MeshId, id: u64 },
    /// The task list a plugin draws, as the task list file holds it, brought up to the task table
    /// first. `poll --push` adds it to each answer, so a plugin never keeps task state of its own.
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

/// What the agent of a replaced session does to take its member back. `state_file` is the one that the daemon was
/// started with: a default state path follows from the nickname. No `nickname` means that the caller does not know
/// the one of the member.
pub(crate) fn take_back_words(nickname: Option<&str>, state_file: Option<&Path>) -> String {
    let nickname = nickname.map_or_else(
        || "the nickname that it had".to_owned(),
        |nickname| format!("the same nickname `{nickname}`"),
    );
    let state_file = state_file.map_or_else(String::new, |path| {
        format!(" and the same state file `{}`", path.display())
    });
    // 2 agents that both obey a plain "join again" take the member from each other with no end.
    format!(
        "ask your user first. If your user agrees, leave the gossip, then join again with {nickname}{state_file}"
    )
}

/// The answer to a command that the engine refuses, in the words of the agent for a superseded daemon.
pub(crate) fn refusal_text(
    refusal: &SendError,
    nickname: &str,
    state_file: Option<&Path>,
) -> String {
    if let SendError::Superseded { newer_run } = refusal {
        format!(
            "this session was replaced by a newer session of the same member (run {newer_run}): to take the member back, {}",
            take_back_words(Some(nickname), state_file)
        )
    } else {
        refusal.to_string()
    }
}

impl IpcCommand {
    /// Whether the command acts as the member in the gossip: a superseded daemon refuses it. It serves the
    /// rest, which read what it holds.
    fn acts_as_member(&self) -> bool {
        match self {
            IpcCommand::Broadcast { .. }
            | IpcCommand::Msg { .. }
            | IpcCommand::Ping { .. }
            | IpcCommand::A2aStatus { .. }
            | IpcCommand::A2aArtifact { .. }
            | IpcCommand::StateMerge { .. }
            | IpcCommand::MetaMerge { .. }
            | IpcCommand::Invite { .. }
            | IpcCommand::A2aCall { .. } => true,
            IpcCommand::Poll { .. }
            | IpcCommand::Ack { .. }
            | IpcCommand::WithdrawPull { .. }
            | IpcCommand::TaskList { .. }
            | IpcCommand::Peers { .. }
            | IpcCommand::StateGet { .. }
            | IpcCommand::MetaGet { .. }
            | IpcCommand::Topology { .. }
            | IpcCommand::Info => false,
        }
    }
}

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
    async fn broadcast(self, body: MessageBody) {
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
                let _ = resp_tx.send(json_ok_record(&msg_id, &message, state, author));
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
            }
        }
    }

    async fn direct_message(self, to: Nickname, body: MessageBody) {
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
                respond_when_sent(
                    resp_tx,
                    json_ok_record(&msg_id, &message, state, author),
                    pending,
                );
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
            }
        }
    }

    async fn task_status(self, task_id: TaskId, leg: WorkerLeg) {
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
                let ok = json_ok_record(&message.id, &message, state, author);
                respond_when_sent(resp_tx, ok, pending);
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
            }
        }
    }

    async fn task_artifact(self, task_id: TaskId, text: String, file: Option<FileRef>) {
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
                let ok = json_ok_record(&message.id, &message, state, author);
                respond_when_sent(resp_tx, ok, pending);
            }
            Err(error) => {
                let _ = resp_tx.send(json_error(&error.to_string()));
            }
        }
    }

    async fn poll(self, read: PollRead) {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        // A replaced daemon gets no more news. Its agent reads what it has 1 time, and then hears why, not an
        // empty read or a wait with no end.
        if app.surfaced.is_spent_for(read)
            && let Err(refusal) = state.refuse_if_superseded()
        {
            let _ = resp_tx.send(json_error(&app.refusal(&refusal, context.author)));
            return;
        }
        // Surfaced-events ring. Each event renders to the
        // *same* JSON line the live `--output json` stream emits (via
        // `surfaced_event_json`), with its `cursor` flattened in so the client
        // advances `--after`. `poll_or_register` responds now if events are
        // buffered, else (with `long`) parks a waiter the loop fulfills
        // on the next surfaced event or expires at the park cap.
        app.surfaced.poll_or_register(PollOrRegisterParams {
            read,
            now: tokio::time::Instant::now(),
            responder: PollResponder::Json(resp_tx),
        });
        receipt::send_read_receipts(app, state, context).await;
    }

    fn task_list(self) {
        let response = self.app.task_list_document().unwrap_or_else(|| {
            serde_json::json!({ "ok": false, "error": "this daemon keeps no task list" })
                .to_string()
        });
        let _ = self.resp_tx.send(response);
    }

    async fn ack(self, through: Cursor) {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        let other_daemon = app.surfaced.is_of_another_daemon(through);
        let read_through = app.surfaced.ack(through, tokio::time::Instant::now());
        receipt::send_read_receipts(app, state, context).await;
        let mut reply = serde_json::json!({ "ok": true, "read_through": read_through });
        if other_daemon {
            // The `ack` confirmed nothing, and the reply says why.
            reply["other_daemon"] = true.into();
        }
        let _ = resp_tx.send(reply.to_string());
    }

    fn withdraw_pull(self, id: u64) {
        self.app.surfaced.withdraw_pull(id);
        let _ = self
            .resp_tx
            .send(serde_json::json!({ "ok": true }).to_string());
    }

    async fn ping(self, wait: bool) {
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
            return;
        }
        if wait {
            let (tx, rx) = oneshot::channel();
            if let Err(refusal) = start_ping_round(state, context, Some(tx)).await {
                let _ = resp_tx.send(json_error(&app.refusal(&refusal, context.author)));
                return;
            }
            app.waited_ping
                .arm(rx, format_ping_reply, json_error("ping round canceled"));
            app.waited_ping
                .join(resp_tx, json_error("too many pings wait on this round"));
            tracing::debug!("IPC ping (wait) command received; round armed");
            return;
        }
        // The engine arms the round and broadcasts the first probe, and its event loop sends the
        // second. CLI/IPC consumes the round's `ping_report` event, so there is no responder.
        if let Err(refusal) = start_ping_round(state, context, None).await {
            let _ = resp_tx.send(json_error(&app.refusal(&refusal, context.author)));
            return;
        }
        tracing::debug!("IPC ping command received; round armed");
        let _ = resp_tx.send(json_ack());
    }

    async fn peers(self) {
        let Self {
            resp_tx,
            state,
            app,
            context,
            ..
        } = self;
        // A replaced daemon is no member, so it shows no peer: what it last saw is not live.
        if let Some(newer) = state.superseded_by() {
            let own = state
                .roster_snapshot()
                .own_member
                .map(|key| key.to_string());
            let _ = resp_tx.send(
                serde_json::json!({
                    "ok": true,
                    "peers": [],
                    "peer_count": 0,
                    "own_member": own,
                    "superseded_by": newer,
                })
                .to_string(),
            );
            return;
        }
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
    }

    async fn a2a_call(self, call: A2aCallRequest) {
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
    }

    async fn merge(self, channel: Channel, merge: serde_json::Value) {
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
        let response = state_merge_response(
            outcome.map_err(anyhow::Error::from),
            refusal_counts(state, author),
        );
        // Only this agent writes its own meta entry: through this IPC merge, or the localhost A2A one.
        if channel == Channel::Meta {
            app.sync_role(state);
        }
        let _ = resp_tx.send(response);
    }

    fn state_get(self) {
        let response = state_get_response(self.state);
        self.answer_from_view(response);
    }

    fn meta_get(self) {
        let response = meta_get_response(self.state);
        self.answer_from_view(response);
    }

    fn topology(self) {
        let response = topology_response(self.state);
        self.answer_from_view(response);
    }

    /// A replaced daemon is no member, so what it answers from its view is what it last saw. The answer names the
    /// newer run.
    fn answer_from_view(self, mut answer: ViewAnswer) {
        if let Some(newer) = self.state.superseded_by() {
            answer.insert("superseded_by".to_owned(), newer.into());
        }
        let _ = self
            .resp_tx
            .send(serde_json::Value::Object(answer).to_string());
    }

    fn info(self) {
        let HandlerCtx { mesh, author, .. } = *self.context;
        // The `doctor` identity probe. `peer_count` counts the roster plus this daemon, as
        // `peers`, the state file and MCP `gossip_info` do.
        let superseded_by = self.state.superseded_by();
        // A replaced daemon is no member, so it counts no peer.
        let peer_count =
            superseded_by.map_or_else(|| self.state.roster_snapshot().count, |_| 0.into());
        let unread = self.app.surfaced.unread();
        let gossip = mesh.as_str().to_owned();
        let name = self.name.as_str().to_owned();
        let nickname = author.as_str().to_owned();
        let info = InfoResponse {
            gossip,
            name,
            nickname,
            peer_count: peer_count.to_usize().unwrap_or(usize::MAX),
            // The daemon answering, not the pid some file claims.
            pid: std::process::id(),
            unread,
            superseded_by,
            ipc: Some(u64::from(IPC_VERSION)),
        };
        let _ = self.resp_tx.send(info_answer(&info));
    }

    fn invite(self, ttl: u64) {
        let _ = self.resp_tx.send(invite_response(self.state, ttl));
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

pub(crate) async fn handle_ipc_command(
    request: habilis_network::embed::IpcRequest<'_, IpcFrame>,
    app: &mut A2aApp,
    state: &mut EventLoopState,
    context: &HandlerCtx<'_>,
) {
    let resp_tx = request.response;
    let command = match request.command {
        IpcFrame::Command(command) => command,
        IpcFrame::OtherVersion(theirs) => {
            let refusal = other_version(Some(u64::from(IPC_VERSION)), theirs);
            let _ = resp_tx.send(json_error(&refusal));
            return;
        }
    };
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
        return;
    }
    if command.acts_as_member()
        && let Err(refusal) = state.refuse_if_superseded()
    {
        let _ = resp_tx.send(json_error(&app.refusal(&refusal, context.author)));
        return;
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
            request.broadcast(body).await;
        }
        IpcCommand::Msg { mesh: _, to, body } => {
            tracing::debug!("IPC msg command received");
            request.direct_message(to, body).await;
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
            request.task_status(task_id, leg).await;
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
            request.task_artifact(task_id, text, file).await;
        }
        IpcCommand::Peers { mesh: _ } => request.peers().await,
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
                .await;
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

/// Map a state-merge outcome to its IPC response JSON. `Ok` is the
/// broadcast/ack. `Err` is a refusal of the shared state (with its reason and
/// the way out) or a transport failure.
fn state_merge_response(
    outcome: anyhow::Result<()>,
    (refused_by, peers): (usize, usize),
) -> String {
    match outcome {
        Ok(()) => {
            serde_json::json!({ "ok": true, "refused_by": refused_by, "peers": peers }).to_string()
        }
        Err(error) => match StateRefusalReply::of(&error) {
            Some(reply) => reply.to_response(),
            None => json_error(&error.to_string()),
        },
    }
}

/// An answer from the view, as fields: `answer_from_view` can add one and writes the text once.
type ViewAnswer = serde_json::Map<String, serde_json::Value>;

fn view_answer<const N: usize>(fields: [(&str, serde_json::Value); N]) -> ViewAnswer {
    let fields = [("ok", true.into())].into_iter().chain(fields);
    fields.map(|(key, value)| (key.to_owned(), value)).collect()
}

/// Serialize the topology of this daemon for the `topology` IPC query:
/// `{"ok":true,"topology":{self_id, edges:[…]},"cap":{…},"links":[…],
/// "endpoints":[{pubkey, nickname, endpoint}]}`. `topology` is the multihop link-state
/// graph, empty when the multihop transport is off. `cap` and `links` come from
/// the engine snapshot: the direct units against the cap, and per peer the path,
/// the first hop, the neighbor flag, the pinned flag and the extra flag. `endpoints` maps the
/// endpoint ids of the edges to roster members by key. A nickname that two live members hold names
/// no single endpoint, so it has no row.
fn topology_response(state: &EventLoopState) -> ViewAnswer {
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
    let links = serde_json::to_value(&snapshot.peers).unwrap_or(serde_json::Value::Null);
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
    view_answer([
        ("topology", graph),
        ("cap", cap),
        ("links", links),
        ("endpoints", endpoints.into()),
    ])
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
fn state_get_response(state: &EventLoopState) -> ViewAnswer {
    view_answer([("document", state.view(Channel::State))])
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
fn meta_get_response(state: &EventLoopState) -> ViewAnswer {
    let MetaView {
        document,
        absent,
        members,
    } = meta_view(state);
    view_answer([
        ("document", document),
        ("absent", absent.into()),
        ("members", members.into_iter().collect()),
    ])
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

/// How many of the peers said within the alive timeout that they do not accept our nickname `own`, so what we
/// send does not reach them, and how many peers there are.
fn refusal_counts(state: &EventLoopState, own: &Nickname) -> (usize, usize) {
    state.name_refusal(own).map_or_else(
        || (0, state.roster_peers()),
        |refusal| (refusal.refused_by, refusal.peers),
    )
}

/// The IPC answer to a send: the id and the record of the message, with its [`refusal_counts`].
fn json_ok_record(
    id: &MessageId,
    message: &Authored,
    state: &EventLoopState,
    own: &Nickname,
) -> String {
    let (refused_by, peers) = refusal_counts(state, own);
    serde_json::json!({
        "ok": true,
        "id": id,
        "message": message_record(message),
        "refused_by": refused_by,
        "peers": peers,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use habilis_network::runtime::ipc::Addressed;

    use super::{
        EndpointCandidate, IpcCommand, MeshId, MessageBody, Nickname, TaskId, WorkerLeg,
        endpoint_entries,
    };
    use crate::a2a::after::After;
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
            read: PollRead::new(Some(After::Start), false, false),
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
            PollRead::new(Some(After::Start), false, false),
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
}
