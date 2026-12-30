use std::future::Future;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use habilis_network::protocol::{
    JoinTarget, LookupSet, MeshId, MeshName, MessageBody, Nickname, Password, RelayList,
};
use habilis_network::runtime::SendError;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ContentBlock,
    ErrorData as McpError, GetPromptRequestParams, GetPromptResponse, GetTaskParams, GetTaskResult,
    ListPromptsResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities, ServerConfig,
    UpdateTaskParams,
};
use rmcp::service::{MaybeSendFuture, RequestContext};
use rmcp::{RoleServer, ServerHandler, tool, tool_router};

use super::agent_meta::AgentMeta;
use super::bell_command::{self, TOPIC_SETTLE_SECS};
use super::daemon_bridge::{
    DaemonBridge, DaemonLaunch, DaemonTuning, JoinCommand, ResolvedDaemon, session_refusal,
    terminal_join_error,
};
use super::joined_gossip::JoinedGossip;
use super::joined_room::JoinedRoom;
use super::mcp_task_registry::McpTaskRegistry;
use super::pull_confirms::{PendingPull, PullConfirms};
use super::unread_note::UnreadNote;
use super::{
    A2aCallArgs, ApplyMetaMergeArgs, ApplyStateMergeArgs, CreateMeshArgs, Delivery,
    DiscoverMeshesArgs, DiscoverResult, DiscoveredMesh, FetchMessagesArgs, FetchMessagesResult,
    JoinMeshArgs, ListGossipsResult, MCP_INSTRUCTIONS, MeshRef, NoArgs, SendBroadcastArgs,
    SendMsgArgs, TaskArtifactArgs, TaskStatusArgs, TopicMeshArgs, VersionResult, mcp_app, ok_json,
    parse_nickname, parse_peer, parse_state_file, parse_task_id, parse_task_state, prompt_catalog,
    worker_leg_message,
};
use crate::a2a::after::After;
use crate::a2a::cursor::Cursor;
use crate::a2a::ipc_command::{IpcCommand, refusal_text};
use crate::a2a::poll_read::PollRead;
use crate::a2a::status_update_params::Progress;
use crate::a2a::{Waiting, WorkerLeg, surfaced_event};
use crate::api::{Directory, DirectoryError};
use crate::cli::a2a_call_request::A2aCallRequest;
use crate::cli::a2a_call_sugar::A2aCallSugar;
use crate::cli::args::{lookup, resolved};
use crate::cli::{password_flag, session};
use crate::topic;
use crate::topology_doc::{TopologyDoc, render, warnings};

/// Tools whose own result already says what waits to be read, so an unread note would repeat it.
/// `fetch_messages` is not one: a read clears the count, so a note after it says that more came.
const TOOLS_THAT_REPORT_UNREAD: [&str; 2] = ["list_gossips", "open_inbox"];

pub(crate) struct AgentGossipServer {
    bridge: DaemonBridge,
    tasks: McpTaskRegistry,
    delivery: Delivery,
    /// Shared with the transport, which the service owns for as long as it runs.
    pulls: Arc<PullConfirms>,
}

impl AgentGossipServer {
    pub(crate) fn new(tuning: DaemonTuning, delivery: Delivery) -> Self {
        Self {
            bridge: DaemonBridge::new(tuning),
            tasks: McpTaskRegistry::new(),
            delivery,
            pulls: Arc::new(PullConfirms::new(tuning)),
        }
    }

    pub(crate) fn pulls(&self) -> Arc<PullConfirms> {
        Arc::clone(&self.pulls)
    }

    /// Answer a create or a join: report this agent into the meta channel of the room, and hand
    /// the agent its bell unless a plugin delivers. A failed meta write is reported, not raised:
    /// the room serves without the entry. A daemon the join found running is used as it is; a
    /// started one is looked up.
    async fn joined(
        &self,
        room: JoinedRoom,
        about: AgentMeta,
        settle_secs: Option<u64>,
    ) -> Result<CallToolResult, McpError> {
        let (mesh, running) = room.into_parts();
        let entry = about.merge_for(&mesh.nickname);
        let daemon = match running {
            Some(daemon) => Ok(daemon),
            None => self.bridge.resolve().await,
        };
        let merged = match daemon {
            Ok(daemon) => self.meta_merge(&daemon, entry).await.map(|_| ()),
            Err(error) => Err(error),
        };
        let meta_error = merged.err().map(|error| error.message.into_owned());
        let bell = match self.delivery {
            Delivery::Plugin => None,
            Delivery::Pull => Some(bell_command::bell_command(
                &mesh.gossip,
                &mesh.nickname,
                settle_secs,
            )),
        };
        ok_json(JoinedGossip::new(mesh, bell, meta_error))
    }

    /// Merge `merge` into this agent's entry of the room's meta channel.
    async fn meta_merge(
        &self,
        daemon: &ResolvedDaemon,
        merge: serde_json::Value,
    ) -> Result<CallToolResult, McpError> {
        let raw = self
            .bridge
            .send_ipc(
                daemon,
                &IpcCommand::MetaMerge {
                    mesh: daemon.mesh.clone(),
                    merge,
                },
            )
            .await?;
        ipc_state_merge_result(&raw)
    }

    /// The room this session is in, for a join of the room `gossip_id`: reused when it is that room
    /// and no other nickname or state file is asked for. A session is in one room at a time, so any other
    /// room, or another nickname, is refused. A daemon of that room that a newer run replaced is no member
    /// of it, and the join is refused too: a join of its own would replace the newer session, which could
    /// then do the same, in turns. The user decides, so the refusal says to ask, leave and join again.
    async fn reuse_live(
        &self,
        gossip_id: &str,
        nickname: Option<&Nickname>,
        state_file: Option<&str>,
    ) -> Result<Option<ResolvedDaemon>, McpError> {
        let Some(daemon) = self.bridge.live().await? else {
            return refuse_if_in_a_room().map(|()| None);
        };
        if daemon.mesh.as_str() != gossip_id {
            return refuse_if_in_a_room().map(|()| None);
        }
        if nickname.is_some_and(|wanted| *wanted != daemon.nickname) {
            return Err(McpError::invalid_params(
                format!(
                    "already in gossip {} as `{}` — leave first to rejoin under a different nickname",
                    daemon.mesh, daemon.nickname
                ),
                None,
            ));
        }
        if state_file.is_some_and(|wanted| Path::new(wanted) != daemon.state_file) {
            return Err(McpError::invalid_params(
                format!(
                    "already in gossip {} as `{}` with the state file {} — leave first to rejoin with a different one",
                    daemon.mesh,
                    daemon.nickname,
                    daemon.state_file.display()
                ),
                None,
            ));
        }
        if let Some(newer_run) = daemon.superseded_by {
            return Err(McpError::invalid_params(
                refusal_text(
                    &SendError::Superseded { newer_run },
                    daemon.nickname.as_str(),
                    daemon.named_state_file(),
                ),
                None,
            ));
        }
        Ok(Some(daemon))
    }

    /// Join the room `launch.gossip_id`: the session's running daemon when it is that room, or a new
    /// daemon started by `launch`. The membership lock spans the check and the start, so two joins at
    /// once start one daemon.
    async fn join_or_reuse(
        &self,
        launch: RoomLaunch<'_>,
        about: AgentMeta,
    ) -> Result<CallToolResult, McpError> {
        let membership = self.bridge.lock_membership().await;
        if let Some(daemon) = self
            .reuse_live(
                &launch.gossip_id,
                launch.nickname.as_ref(),
                launch.state_file.as_deref(),
            )
            .await?
        {
            drop(membership);
            return self
                .joined(
                    JoinedRoom::Running(daemon),
                    about.again(),
                    launch.settle_secs,
                )
                .await;
        }
        if let Some(refusal) = launch.terminal_join {
            return Err(refusal);
        }
        let mut options = Vec::new();
        if let Some(nick) = &launch.nickname {
            options.extend(["--nickname".to_owned(), nick.as_str().to_owned()]);
        }
        options.extend(state_file_option(launch.state_file));
        let (result, _) = self
            .bridge
            .spawn_daemon(DaemonLaunch {
                subcommand: launch.subcommand,
                options: &options,
                target: Some(launch.target),
                stdin_secret: launch.stdin_secret,
            })
            .await?;
        drop(membership);
        self.joined(JoinedRoom::Started(result), about, launch.settle_secs)
            .await
    }

    /// Take back the read of a cancelled call. A failure is only logged: the daemon gives the reader
    /// up by itself, a little later.
    async fn withdraw(&self, daemon: &ResolvedDaemon, read: PollRead) {
        let (PollRead::Pull { id } | PollRead::Take { id }) = read else {
            return;
        };
        let withdraw = IpcCommand::WithdrawPull {
            mesh: daemon.mesh.clone(),
            id,
        };
        let reply = self.bridge.send_ipc(daemon, &withdraw).await;
        if let Err(error) = reply.and_then(|raw| parse_ipc_reply(&raw)) {
            tracing::warn!(target: "agent_gossip::a2a", %error, "the cancelled read was not withdrawn");
        }
    }

    /// Add the unread note to a finished tool call, for an agent that learns of messages only by
    /// pulling.
    async fn note_unread(&self, tool: &str, response: CallToolResponse) -> CallToolResponse {
        let CallToolResponse::Complete(mut result) = response else {
            return response;
        };
        let pulls = self.delivery == Delivery::Pull;
        if pulls
            && result.is_error != Some(true)
            && !TOOLS_THAT_REPORT_UNREAD.contains(&tool)
            // The note only adds to a call that worked: a room that cannot be read has none.
            && let Some(note) = UnreadNote::of(self.bridge.room().await.ok().flatten())
        {
            result.content.push(note.content());
        }
        CallToolResponse::Complete(result)
    }
}

#[tool_router(vis = "pub(crate)")]
impl AgentGossipServer {
    #[tool(
        description = "Return the gossip room of this session as `{room}`: its gossip id, name, nickname, peer count, pid and unread count, or `null` when the session is in none. A session is in one room at a time; this MCP server, an earlier server under the same harness, or the CLI under that harness may have started it. Rooms of other sessions on this machine are not shown."
    )]
    async fn list_gossips(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        let room = self.bridge.room().await?;
        ok_json(ListGossipsResult { room })
    }

    #[tool(
        description = "Open the live inbox of this session's room. A client that renders MCP Apps shows it as a view that keeps reading new messages, with a \"Handle in chat\" button that hands one message to you as the user's next prompt; any other client gets the same `{room}` as `list_gossips`. Call it when the user asks to see or watch the inbox. Reply with nothing beyond what the view shows."
    )]
    async fn open_inbox(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        let room = self.bridge.room().await?;
        ok_json(ListGossipsResult { room })
    }

    #[tool(
        description = "Create a new gossip and become its first member. A session is in one gossip at a time, so this is refused while you are in one: leave first. Starts a local daemon shared with the CLI and UI mods, and returns `{gossip, name, nickname, pubkey}`. After creating, reply with ONLY these plain-text lines (no code fence): `💬 created `#$NAME` and joined as `<$NICKNAME>`` on line 1, `others can join with:` on line 2, and the bare gossip id `$GOSSIP` in a code span on line 3 (add `advertising on `#$DIRECTORY`` only if advertised, and `joiners must also pass `--password=<pw>`` only if password-protected — never echo the password)."
    )]
    async fn create_gossip(
        &self,
        Parameters(args): Parameters<CreateMeshArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        use clap::ValueEnum as _;
        let relay_urls = if args.relay_urls.is_empty() {
            None
        } else {
            Some(
                RelayList::from_str(&args.relay_urls.join(",")).map_err(|error| {
                    McpError::invalid_params(format!("invalid relay list: {error}"), None)
                })?,
            )
        };
        let lookups = lookup::lookups_or_public(&args.lookup);
        let _resolved = resolved::resolve(&lookups, relay_urls, &args.transport)
            .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
        let name = match args.name {
            None => MeshName::random(),
            Some(raw) => MeshName::try_new(&raw).map_err(|error| {
                McpError::invalid_params(format!("invalid gossip name: {error}"), None)
            })?,
        };
        let nickname = parse_nickname(args.nickname)?;
        let state_file = parse_state_file(args.state_file)?;
        let directory: Option<MeshName> = match args.directory {
            None => None,
            // Without `advertise` the directory would be dropped, and the agent would report the
            // room as listed where nobody can find it.
            Some(_) if !args.advertise => {
                return Err(McpError::invalid_params(
                    "`directory` needs `advertise: true`: a room is listed in a directory only when it is advertised",
                    None,
                ));
            }
            Some(raw) => Some(MeshName::try_new(&raw).map_err(|error| {
                McpError::invalid_params(format!("invalid directory name: {error}"), None)
            })?),
        };

        let mut cli_args = vec!["--name".to_owned(), name.as_str().to_owned()];
        if let Some(nick) = nickname {
            cli_args.push("--nickname".to_owned());
            cli_args.push(nick.as_str().to_owned());
        }
        cli_args.extend(state_file_option(state_file));
        for item in &args.lookup {
            if let Some(value) = item.to_possible_value() {
                cli_args.push("--lookup".to_owned());
                cli_args.push(value.get_name().to_owned());
            }
        }
        for url in &args.relay_urls {
            cli_args.push("--relay-url".to_owned());
            cli_args.push(url.clone());
        }
        for item in &args.transport {
            if let Some(value) = item.to_possible_value() {
                cli_args.push("--transport".to_owned());
                cli_args.push(value.get_name().to_owned());
            }
        }
        if args.advertise {
            match directory {
                Some(directory_name) => {
                    cli_args.push(format!("--advertise={}", directory_name.as_str()));
                }
                None => cli_args.push("--advertise".to_owned()),
            }
        }

        let membership = self.bridge.lock_membership().await;
        refuse_if_in_a_room()?;
        let (result, _) = self
            .bridge
            .spawn_daemon(DaemonLaunch {
                subcommand: "create",
                options: &cli_args,
                target: None,
                stdin_secret: args.password.as_deref(),
            })
            .await?;
        drop(membership);
        let about = AgentMeta::of(args.model, context.client_info().as_ref());
        self.joined(JoinedRoom::Started(result), about, None).await
    }

    #[tool(
        description = "Join an existing gossip by its identifier or invite. Idempotent when already in the same gossip; refused while you are in another one, since a session is in one gossip at a time: leave first. If a newer session replaced this one (`superseded_by` in `list_gossips`), this call is refused: ask your user, and if they agree, `leave_gossip`, then join again with the nickname and state file that the refusal names. Joining a password-protected gossip without `password` answers with a command for the user to run in their own terminal, so the password does not pass through this chat: give the user that command, and once they ran it the room is in `list_gossips`. After joining, reply with ONLY this plain-text line (no code fence): `💬 joined `#$NAME` as `<$NICKNAME>``."
    )]
    async fn join_gossip(
        &self,
        Parameters(args): Parameters<JoinMeshArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let about = AgentMeta::of(args.model.clone(), context.client_info().as_ref());
        let target: JoinTarget = args.gossip.parse().map_err(|error| {
            McpError::invalid_params(format!("invalid gossip target: {error}"), None)
        })?;
        let nickname = parse_nickname(args.nickname)?;
        let state_file = parse_state_file(args.state_file)?;
        // The MCP spec forbids a form that asks for a password, so a protected room is joined from a
        // terminal of the user, and the password never passes through the client.
        let locked =
            args.password.is_none() && password_flag::password_requirement(&target).is_some();
        let terminal_join: Option<McpError> = locked
            .then(|| {
                terminal_join_error(&JoinCommand {
                    gossip: &args.gossip,
                    nickname: nickname.as_ref().map(Nickname::as_str),
                    state_file: state_file.as_deref(),
                })
            })
            .transpose()?;
        // A protected invite names no room before its password, so no running daemon can be reused.
        if matches!(target, JoinTarget::Invite(_))
            && let Some(refusal) = terminal_join
        {
            return Err(refusal);
        }
        let gossip_id = gossip_of(target, args.password.as_deref()).await?;
        let launch = RoomLaunch {
            gossip_id,
            nickname,
            state_file,
            subcommand: "join",
            target: &args.gossip,
            stdin_secret: args.password.as_deref(),
            settle_secs: None,
            terminal_join,
        };
        self.join_or_reuse(launch, about).await
    }

    #[tool(
        description = "Join a public gossip derived deterministically from a shared string — no id to share. Idempotent when already in that topic gossip; refused while you are in another one: leave first. If a newer session replaced this one (`superseded_by` in `list_gossips`), this call is refused: ask your user, and if they agree, `leave_gossip`, then join again with the nickname and state file that the refusal names. After joining, reply with ONLY this plain-text line (no code fence): `💬 joined topic `$TOPIC` as `<$NICKNAME>``."
    )]
    async fn topic_gossip(
        &self,
        Parameters(args): Parameters<TopicMeshArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let about = AgentMeta::of(args.model.clone(), context.client_info().as_ref());
        let derived = topic::derive_topic_mesh(&args.string)
            .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
        let nickname = parse_nickname(args.nickname)?;
        let state_file = parse_state_file(args.state_file)?;

        let launch = RoomLaunch {
            gossip_id: derived.to_string(),
            nickname,
            state_file,
            subcommand: "topic",
            target: &args.string,
            stdin_secret: None,
            settle_secs: Some(TOPIC_SETTLE_SECS),
            terminal_join: None,
        };
        self.join_or_reuse(launch, about).await
    }

    #[tool(
        description = "Leave the gossip of this session. No-op if not in one. Answers `ok: false` with the error when the daemon did not confirm its stop in time. After leaving, reply with ONLY `💬 left `#$NAME`` (or `💬 left topic `$TOPIC`` for a topic gossip, or `💬 not in a gossip.` if not in one)."
    )]
    async fn leave_gossip(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        ok_json(self.bridge.leave().await?)
    }

    #[tool(
        description = "Browse a directory for advertised gossips — no id needed. Returns gossips others published with `create_gossip { advertise: true }`, most peers first; pass a returned `gossip` to `join_gossip`."
    )]
    async fn discover_gossips(
        &self,
        Parameters(args): Parameters<DiscoverMeshesArgs>,
    ) -> Result<CallToolResult, McpError> {
        run_discover_gossips(args).await
    }

    #[tool(
        description = "Broadcast a message to your gossip. Returns the new message's id and authoritative record."
    )]
    async fn send_broadcast(
        &self,
        Parameters(args): Parameters<SendBroadcastArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let body = MessageBody::try_new(&args.text)
            .map_err(|error| McpError::invalid_params(format!("{error}"), None))?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::Broadcast {
                    mesh: daemon.mesh.clone(),
                    body,
                },
            )
            .await?;
        ipc_ok_result(&raw)
    }

    #[tool(
        description = "Send a private chat message to one peer in your gossip. Use `a2a_call` to delegate a task."
    )]
    async fn send_msg(
        &self,
        Parameters(args): Parameters<SendMsgArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let body = MessageBody::try_new(&args.text)
            .map_err(|error| McpError::invalid_params(format!("{error}"), None))?;
        let to = parse_peer(&args.to)?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::Msg {
                    mesh: daemon.mesh.clone(),
                    to,
                    body,
                },
            )
            .await?;
        ipc_sent_result(&raw)
    }

    #[tool(
        description = "Return buffered events from your gossip. The daemon tracks what this session read, events a plugin already delivered included, so repeat cursor-less calls return only new traffic. Pass `after`, a `cursor` or `start`, to replay; pass `long: true` to long-poll while actively watching."
    )]
    async fn fetch_messages(
        &self,
        Parameters(args): Parameters<FetchMessagesArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        self.pulls.settled().await;
        let daemon = self.bridge.resolve().await?;
        // Only the agent's own cursor-less read moves the daemon's read cursor: a replay or a peek
        // must not confirm a batch that a plugin still has to deliver.
        let after = args
            .after
            .as_deref()
            .map(str::parse::<After>)
            .transpose()
            .map_err(|error| {
                McpError::invalid_params(format!("`after` is `start` or a cursor: {error}"), None)
            })?;
        let read = match (after, args.peek) {
            (None, false) if args.long => PollRead::Pull { id: rand::random() },
            (None, false) => PollRead::Take { id: rand::random() },
            (after, peek) => PollRead::new(after, args.long, peek),
        };
        let poll = IpcCommand::Poll {
            mesh: daemon.mesh.clone(),
            read,
        };
        let raw = tokio::select! {
            raw = self.bridge.send_ipc(&daemon, &poll) => raw?,
            () = context.ct.cancelled() => {
                self.withdraw(&daemon, read).await;
                return Err(McpError::internal_error("the client cancelled the call", None));
            }
        };
        if raw == surfaced_event::SHUTDOWN_SENTINEL || raw.trim().is_empty() {
            return ok_json(FetchMessagesResult {
                messages: Vec::new(),
                current_cursor: None,
                other_daemon: false,
                missed_before: None,
                lost_to_bytes: None,
                lost_bytes: None,
            });
        }
        // The poll answers its entries as an array, or a refusal as an object: only the refusal is read
        // whole, so a long batch is parsed once.
        if !raw.trim_start().starts_with('[') {
            parse_ipc_reply(&raw)?;
            return Err(McpError::internal_error(
                format!("the daemon answered a poll with no entries: {raw}"),
                None,
            ));
        }
        let entries: Vec<Box<serde_json::value::RawValue>> =
            serde_json::from_str(&raw).map_err(|error| {
                McpError::internal_error(format!("parse poll reply: {error}"), None)
            })?;
        let result = fetch_result(entries);
        // A pull and a take send no `after`, so the cursor of their answer is that of its last event.
        if matches!(read, PollRead::Pull { .. } | PollRead::Take { .. })
            && let Some(through) = result.current_cursor
        {
            self.pulls.expect_answer(PendingPull {
                request: context.id,
                daemon,
                through,
            });
        }
        ok_json(result)
    }

    #[tool(description = "Return your gossip's id, nickname, peer count, and live peer roster.")]
    async fn gossip_info(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::Peers {
                    mesh: daemon.mesh.clone(),
                },
            )
            .await?;
        let parsed = parse_ipc_reply(&raw)?;
        let mesh = MeshRef::from(&daemon);
        let peer_count_raw = parsed.get("peer_count").and_then(serde_json::Value::as_u64);
        let peer_count: usize = peer_count_raw
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(daemon.peer_count);
        let peers = parsed
            .get("peers")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        let info = serde_json::json!({
            "gossip": mesh.gossip,
            "name": mesh.name,
            "nickname": mesh.nickname,
            "pubkey": mesh.pubkey,
            "peer_count": peer_count,
            "peers": peers,
        });
        ok_json(naming_newer_run(&parsed, info))
    }

    #[tool(
        description = "Measure round-trip time to each peer in your gossip. Broadcasts a ping, collects pongs, and returns peers with RTT in milliseconds."
    )]
    async fn ping(&self, Parameters(_): Parameters<NoArgs>) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::Ping {
                    mesh: daemon.mesh.clone(),
                    wait: true,
                },
            )
            .await?;
        let parsed = parse_ipc_reply(&raw)?;
        let peers = parsed
            .get("peers")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        ok_json(serde_json::json!({ "peers": peers }))
    }

    #[tool(
        description = "Report the agent-gossip binary version (crate version + git sha). A local check — needs no active gossip."
    )]
    async fn gossip_version(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        ok_json(VersionResult {
            version: crate::version(),
        })
    }

    #[tool(
        description = "Return the full agent manual — every command, JSON event, and common workflow. Needs no active gossip."
    )]
    async fn gossip_manual(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        Ok(CallToolResult::success(vec![ContentBlock::text(
            include_str!("../../../../docs/manual.txt"),
        )]))
    }

    #[tool(
        description = "As the WORKER on a task you're serving, emit a TaskStatusUpdate (`working`, `input-required`, `completed`, `failed`, `canceled`, `rejected`)."
    )]
    async fn task_status(
        &self,
        Parameters(args): Parameters<TaskStatusArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let task_id = parse_task_id(&args.task_id)?;
        let state = parse_task_state(&args.state)?;
        let progress = args
            .progress
            .map(Progress::try_from)
            .transpose()
            .map_err(|error| McpError::invalid_params(error, None))?;
        let named: Option<Waiting> = args
            .waiting_on
            .as_deref()
            .map(Waiting::parse_on)
            .transpose()
            .map_err(|_| {
                McpError::invalid_params(r#"waiting_on is "user" or "initiator""#, None)
            })?;
        let waiting = named.unwrap_or_default();
        let leg = WorkerLeg::parse(state, args.note, progress, waiting)
            .map_err(|error| McpError::invalid_params(worker_leg_message(error), None))?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::A2aStatus {
                    mesh: daemon.mesh.clone(),
                    task_id,
                    leg,
                },
            )
            .await?;
        ipc_sent_result(&raw)
    }

    #[tool(
        description = "As the WORKER on a task you're serving, emit a TaskArtifactUpdate — the result. It hands the task in: the task waits on the initiator's review, so send no status after it. The initiator's approval completes the task for you; a follow-up asks for changes, and a new artifact replaces the result."
    )]
    async fn task_artifact(
        &self,
        Parameters(args): Parameters<TaskArtifactArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let task_id = parse_task_id(&args.task_id)?;
        if args.text.trim().is_empty() && args.file.is_none() {
            return Err(McpError::invalid_params(
                "an artifact needs a text or a file",
                None,
            ));
        }
        // The daemon has its own working directory, so a relative path resolves here, as the CLI does.
        let file = args
            .file
            .map(std::path::absolute)
            .transpose()
            .map_err(|error| {
                McpError::invalid_params(format!("resolve artifact file path: {error}"), None)
            })?;
        let file_name: Option<String> = args.file_name.or_else(|| {
            let path_name = file.as_ref().and_then(|path| path.file_name());
            path_name.and_then(|name| name.to_str()).map(str::to_owned)
        });
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::A2aArtifact {
                    mesh: daemon.mesh.clone(),
                    task_id,
                    text: args.text,
                    file,
                    file_name,
                    file_mime: args.file_mime,
                },
            )
            .await?;
        ipc_sent_result(&raw)
    }

    #[tool(
        description = "Call a peer's A2A server over gossip (`SendMessage`, `GetTask`, `ListTasks`, `SubscribeToTask`, `mesh/state.get`, `mesh/meta.get`) and return its JSON-RPC response. `CancelTask` runs on your own daemon: it answers with your record at once and sends the peer the canceled leg."
    )]
    async fn a2a_call(
        &self,
        Parameters(args): Parameters<A2aCallArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let peer = parse_peer(&args.to)?;
        let params = a2a_call_params(&daemon.mesh, &args)?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::A2aCall {
                    mesh: daemon.mesh.clone(),
                    to: peer,
                    method: args.method,
                    params,
                    timeout_secs: args.timeout_secs,
                    file: None,
                    file_name: None,
                    file_mime: None,
                },
            )
            .await?;
        // The daemon's own refusal is `{"ok": false, "error": "<text>"}`, not a JSON-RPC error.
        let response = parse_ipc_reply(&raw)?;
        if !response["error"].is_null() {
            return Err(McpError::internal_error(
                response["error"]["message"]
                    .as_str()
                    .unwrap_or("a2a call failed")
                    .to_owned(),
                None,
            ));
        }
        ok_json(&response)
    }

    #[tool(
        description = "Apply an RFC 7386 JSON Merge Patch to your own slice of the gossip's shared state."
    )]
    async fn apply_state_merge(
        &self,
        Parameters(args): Parameters<ApplyStateMergeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::StateMerge {
                    mesh: daemon.mesh.clone(),
                    merge: serde_json::Value::Object(args.merge),
                },
            )
            .await?;
        ipc_state_merge_result(&raw)
    }

    #[tool(description = "Return the gossip's current shared state document.")]
    async fn get_state(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::StateGet {
                    mesh: daemon.mesh.clone(),
                },
            )
            .await?;
        let parsed = parse_ipc_reply(&raw)?;
        let view = serde_json::json!({ "document": parsed["document"] });
        ok_json(naming_newer_run(&parsed, view))
    }

    #[tool(
        description = "Apply an RFC 7386 JSON Merge Patch to your own entry of the gossip's `meta` channel."
    )]
    async fn apply_meta_merge(
        &self,
        Parameters(args): Parameters<ApplyMetaMergeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        self.meta_merge(&daemon, serde_json::Value::Object(args.merge))
            .await
    }

    #[tool(
        description = "Return the gossip's current `meta` channel document, the absent keys, and `members`: the stable member key behind each slot, or null when no proof of it was verified."
    )]
    async fn get_meta(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::MetaGet {
                    mesh: daemon.mesh.clone(),
                },
            )
            .await?;
        let parsed = parse_ipc_reply(&raw)?;
        let view = serde_json::json!({
            "document": parsed["document"],
            "absent": parsed["absent"],
            "members": parsed["members"],
        });
        ok_json(naming_newer_run(&parsed, view))
    }

    #[tool(
        description = "Draw the mesh topology of your gossip as text: one box per peer, the path each peer uses, and the links between the other peers. Returns `{drawing, warnings}`; print `drawing` verbatim inside a `text` fence and each warning line below it."
    )]
    async fn gossip_topology(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve().await?;
        let mesh = daemon.mesh.clone();
        let topology_raw = self
            .bridge
            .send_ipc(&daemon, &IpcCommand::Topology { mesh: mesh.clone() })
            .await?;
        let peers_raw = self
            .bridge
            .send_ipc(&daemon, &IpcCommand::Peers { mesh })
            .await?;
        let topology = parse_ipc_reply(&topology_raw)?;
        let peers = parse_ipc_reply(&peers_raw)?;
        let doc = TopologyDoc::assemble(daemon.nickname.as_str(), &peers, &topology);
        ok_json(serde_json::json!({
            "drawing": render(&doc),
            "warnings": warnings(&doc),
        }))
    }
}

/// `result`, with the newer run of the member if the daemon of `reply` names one.
fn naming_newer_run(reply: &serde_json::Value, mut result: serde_json::Value) -> serde_json::Value {
    if let Some(newer) = reply.get("superseded_by") {
        result["superseded_by"] = newer.clone();
    }
    result
}

impl ServerHandler for AgentGossipServer {
    fn get_info(&self) -> ServerConfig {
        let base = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources();
        let capabilities: ServerCapabilities = base.enable_prompts().enable_tasks().build();
        let mut config = ServerConfig::new(capabilities);
        config.instructions = Some(MCP_INSTRUCTIONS.to_owned());
        config
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, McpError>> + MaybeSendFuture + '_ {
        let mut tools = Self::tool_router().list_all();
        mcp_app::attach_tool_ui_meta(&mut tools);
        std::future::ready(Ok(ListToolsResult::with_all_items(tools)))
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        let mut tool = Self::tool_router().get(name).cloned()?;
        mcp_app::attach_tool_ui_meta(std::slice::from_mut(&mut tool));
        Some(tool)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        // SEP-2663 leaves the choice to the server: a client that declares the tasks extension
        // takes a task for any call. Discovery listens for seconds, so it runs as one.
        let supports_tasks = context
            .client_capabilities()
            .is_some_and(|caps| caps.supports_tasks());
        if supports_tasks && request.name == "discover_gossips" {
            let raw_args = request.arguments.map_or(
                serde_json::Value::Object(serde_json::Map::new()),
                serde_json::Value::Object,
            );
            let args: DiscoverMeshesArgs = serde_json::from_value(raw_args).map_err(|error| {
                McpError::invalid_params(format!("invalid discover_gossips args: {error}"), None)
            })?;
            let created = self.tasks.spawn(run_discover_gossips(args)).await?;
            return Ok(CallToolResponse::Task(created));
        }

        let tool = request.name.clone();
        let tool_context = ToolCallContext::new(self, request, context);
        let response = Self::tool_router().call(tool_context).await?;
        Ok(self.note_unread(&tool, response).await)
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListResourcesResult, McpError>> + MaybeSendFuture + '_ {
        std::future::ready(Ok(mcp_app::list_resources()))
    }

    fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ReadResourceResponse, McpError>> + MaybeSendFuture + '_ {
        let resource = mcp_app::read_resource(&request.uri);
        let result: Result<ReadResourceResponse, McpError> =
            resource.map(ReadResourceResponse::Complete).ok_or_else(|| {
                McpError::resource_not_found(format!("unknown resource: {}", request.uri), None)
            });
        std::future::ready(result)
    }

    fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListPromptsResult, McpError>> + MaybeSendFuture + '_ {
        std::future::ready(Ok(prompt_catalog::list()))
    }

    fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<GetPromptResponse, McpError>> + MaybeSendFuture + '_ {
        let result = prompt_catalog::get(&request.name, request.arguments.as_ref());
        std::future::ready(result.map(GetPromptResponse::from))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, McpError> {
        self.tasks.get(&request.task_id).await
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        let _ = self.tasks.get(&request.task_id).await?;
        Ok(())
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), McpError> {
        self.tasks.cancel(&request.task_id).await
    }
}

/// The JSON-RPC params of an `a2a_call`: the raw `params` when given, else the ones the
/// `text` / `task_id` / `label` sugar builds, as `agent-gossip a2a call` builds them. `approve`
/// is sugar too, so it is refused beside raw `params`, which would send it as a request for
/// changes.
fn a2a_call_params(mesh: &MeshId, args: &A2aCallArgs) -> Result<serde_json::Value, McpError> {
    if let Some(params) = &args.params {
        if args.approve {
            return Err(McpError::invalid_params(
                "`approve` works with `text` and `task_id`, not with raw `params`: leave `params` out",
                None,
            ));
        }
        return Ok(serde_json::Value::Object(params.clone()));
    }
    let task_id = args
        .task_id
        .as_deref()
        .map(|text| {
            crate::a2a::TaskId::from_uuid_str(text).ok_or_else(|| {
                McpError::invalid_params(format!("task_id must be a task uuid, not {text:?}"), None)
            })
        })
        .transpose()?;
    let sugar = A2aCallSugar {
        mesh,
        text: args.text.as_deref(),
        task_id: task_id.as_ref(),
        label: args.label.as_deref(),
        approve: args.approve,
    };
    let request = A2aCallRequest::parse(&args.method, &sugar)
        .map_err(|error| McpError::invalid_params(format!("{error:#}"), None))?;
    if matches!(request, A2aCallRequest::SendMessage { text, .. } if text.trim().is_empty()) {
        return Err(McpError::invalid_params(blank_send_message(args), None));
    }
    Ok(request.params())
}

/// Why a `SendMessage` with no `text` is refused: a blank task leg is never sent. A call with only a
/// `task_id` most likely meant to read that task.
fn blank_send_message(args: &A2aCallArgs) -> String {
    let hint = if args.task_id.is_some() {
        " To read that task instead, pass method \"GetTask\" with the task_id."
    } else {
        ""
    };
    format!(
        "{} needs a non-blank `text`: the brief of a new task, or the follow-up on `task_id`.{hint}",
        args.method
    )
}

async fn run_discover_gossips(args: DiscoverMeshesArgs) -> Result<CallToolResult, McpError> {
    const GRACE: Duration = Duration::from_millis(1500);
    const MAX: Duration = Duration::from_secs(8);

    // A browse joins the directory under the runtime base too: it cleans up after killed members.
    session::sweep_leftovers();
    let mut directory = Directory::open(args.directory.as_deref(), LookupSet::default())
        .await
        .map_err(|error| match error {
            DirectoryError::InvalidName(_) => McpError::invalid_params(error.to_string(), None),
            DirectoryError::Join(_) | DirectoryError::Leave(_) => {
                McpError::internal_error(error.to_string(), None)
            }
        })?;
    let mut events = directory
        .events()
        .expect("a freshly opened Directory yields its event stream once");
    let deadline = Instant::now() + MAX;
    let mut seen_any = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let wait = if seen_any {
            GRACE.min(remaining)
        } else {
            remaining
        };
        match tokio::time::timeout(wait, events.recv()).await {
            Ok(Some(_)) => seen_any = true,
            Ok(None) | Err(_) => break,
        }
    }
    let mut gossips: Vec<DiscoveredMesh> = directory
        .snapshot()
        .map(|listing| DiscoveredMesh {
            gossip: listing.mesh,
            name: listing.name.as_str().to_owned(),
            peers: listing.peers,
            public: listing.public,
            password: listing.password,
        })
        .collect();
    gossips.sort_by_key(|listing| std::cmp::Reverse(listing.peers));
    let _ = directory.close().await;
    ok_json(DiscoverResult { gossips })
}

/// Refuse a create or a join while the session is in a room, with the daemon's own check: one model
/// of the session's room for the tools and the daemon.
fn refuse_if_in_a_room() -> Result<(), McpError> {
    match session_refusal()? {
        Some(refusal) => Err(McpError::invalid_params(refusal, None)),
        None => Ok(()),
    }
}

/// The gossip id a join target names. An invite hides it until it is redeemed, so it is redeemed
/// here, before any daemon starts: a join that finds the session already in the room must answer
/// that room, not start a second daemon into it.
async fn gossip_of(target: JoinTarget, password: Option<&str>) -> Result<String, McpError> {
    if let JoinTarget::Mesh(mesh_id) = &target {
        return Ok(mesh_id.to_string());
    }
    // `JoinTarget` is `non_exhaustive`: a kind this build does not know cannot be joined.
    let JoinTarget::Invite(invite) = target else {
        return Err(McpError::invalid_params(
            "this join target is of a kind this build cannot join",
            None,
        ));
    };
    let password = password.map(|password| Password::new(password.to_owned()));
    // An invite's password goes through a slow key derivation, which must not stall the runtime.
    let redeemed = tokio::task::spawn_blocking(move || invite.redeem(password.as_ref()))
        .await
        .map_err(|error| McpError::internal_error(format!("redeem the invite: {error}"), None))?;
    let mesh = redeemed.map_err(|error| McpError::invalid_params(error.to_string(), None))?;
    Ok(mesh.to_string())
}

/// The words that hand the state file of a call to the daemon.
fn state_file_option(state_file: Option<String>) -> impl Iterator<Item = String> {
    state_file
        .into_iter()
        .flat_map(|path| ["--state-file".to_owned(), path])
}

/// The room a join asks for, and how it starts the room's daemon when the session is not in it yet.
struct RoomLaunch<'args> {
    gossip_id: String,
    nickname: Option<Nickname>,
    state_file: Option<String>,
    subcommand: &'static str,
    target: &'args str,
    stdin_secret: Option<&'args str>,
    settle_secs: Option<u64>,
    /// Set when this server cannot start the daemon, because only a terminal of the user takes the password. A
    /// daemon that runs already is still reused.
    terminal_join: Option<McpError>,
}

fn check_ipc_error(value: &serde_json::Value) -> Result<(), McpError> {
    if value.get("ok").and_then(serde_json::Value::as_bool) == Some(false) {
        let message = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("daemon request failed");
        return Err(McpError::internal_error(message.to_owned(), None));
    }
    Ok(())
}

pub(super) fn parse_ipc_reply(raw: &str) -> Result<serde_json::Value, McpError> {
    let parsed: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| McpError::internal_error(format!("parse daemon reply: {error}"), None))?;
    check_ipc_error(&parsed)?;
    Ok(parsed)
}

fn ipc_ok_result(raw: &str) -> Result<CallToolResult, McpError> {
    ok_json(parse_ipc_reply(raw)?)
}

/// The result of a fetch from the entries of a poll answer, which the lines about the batch lead.
fn fetch_result(mut entries: Vec<Box<serde_json::value::RawValue>>) -> FetchMessagesResult {
    let marker = entries
        .first()
        .filter(|first| marker_of(first) == Some("other_daemon"));
    let other_daemon = marker.is_some();
    let position = marker
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line.get()).ok())
        .and_then(|line| cursor_of(&line, "cursor"));
    if other_daemon {
        entries.remove(0);
    }
    let mut missed_before: Option<Cursor> = None;
    let mut lost_to_bytes: Option<u64> = None;
    let mut lost_bytes: Option<u64> = None;
    if let Some(first) = entries.first()
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(first.get())
        && val.get("event").and_then(serde_json::Value::as_str) == Some("gap")
    {
        missed_before = cursor_of(&val, "missed_before");
        lost_to_bytes = val.get("lost_to_bytes").and_then(serde_json::Value::as_u64);
        lost_bytes = val.get("lost_bytes").and_then(serde_json::Value::as_u64);
        entries.remove(0);
    }
    let last_item = entries.last();
    let last_parsed =
        last_item.and_then(|item| serde_json::from_str::<serde_json::Value>(item.get()).ok());
    let shown = last_parsed
        .as_ref()
        .and_then(|value| cursor_of(value, "cursor"));
    FetchMessagesResult {
        messages: entries,
        current_cursor: shown.or(position),
        other_daemon,
        missed_before,
        lost_to_bytes,
        lost_bytes,
    }
}

/// The `event` of an entry of a poll answer that is no event of the gossip, or `None` for one that is no object.
fn marker_of(entry: &serde_json::value::RawValue) -> Option<&str> {
    #[derive(serde::Deserialize)]
    struct Marker<'entry> {
        event: Option<&'entry str>,
    }
    serde_json::from_str::<Marker<'_>>(entry.get()).ok()?.event
}

/// The cursor in the field `name` of an entry of a poll answer.
fn cursor_of(entry: &serde_json::Value, name: &str) -> Option<Cursor> {
    entry.get(name)?.as_str()?.parse().ok()
}

/// The answer to a sealed send (`send_msg`, `task_status`, `task_artifact`): its id. The daemon also
/// returns the wire record, whose body is ciphertext only the peer can read: kilobytes of noise in
/// the model's context, so it is left out. The rest of the answer stays.
fn ipc_sent_result(raw: &str) -> Result<CallToolResult, McpError> {
    let mut parsed = parse_ipc_reply(raw)?;
    if let Some(reply) = parsed.as_object_mut() {
        reply.remove("message");
    }
    ok_json(parsed)
}

#[cfg(test)]
mod sent_result_tests {
    /// The answer to a sealed send leaves out the record, and keeps what says that peers refuse us.
    #[test]
    fn the_answer_to_a_sealed_send_says_how_many_peers_refuse_us() {
        let raw = r#"{"ok":true,"id":"a","message":{"body":"sealed"},"refused_by":1,"peers":2}"#;
        let result = super::ipc_sent_result(raw).expect("a reply with ok true is no daemon error");
        let wire = serde_json::to_value(&result).expect("a tool result holds plain data only");
        let text = wire["content"][0]["text"]
            .as_str()
            .expect("ok_json puts the answer in 1 text block");
        let answer: serde_json::Value =
            serde_json::from_str(text).expect("ok_json writes the answer as JSON");
        assert_eq!(
            answer,
            serde_json::json!({ "ok": true, "id": "a", "refused_by": 1, "peers": 2 }),
            "the answer keeps all but the sealed record"
        );
    }

    /// A merge is a send too: an agent that reads only the tool answer must learn that peers drop it.
    #[test]
    fn the_answer_to_a_merge_says_how_many_peers_refuse_us() {
        let raw = r#"{"ok":true,"refused_by":1,"peers":2}"#;
        let result =
            super::ipc_state_merge_result(raw).expect("a reply with ok true is no daemon error");
        let wire = serde_json::to_value(&result).expect("a tool result holds plain data only");
        let text = wire["content"][0]["text"]
            .as_str()
            .expect("ok_json puts the answer in 1 text block");
        let answer: serde_json::Value =
            serde_json::from_str(text).expect("ok_json writes the answer as JSON");
        assert_eq!(
            answer,
            serde_json::json!({ "ok": true, "refused_by": 1, "peers": 2 }),
            "the 2 counts are the only sign of a change that nobody takes"
        );
    }
}

#[cfg(test)]
mod fetch_result_tests {
    /// A daemon that surfaced nothing yet still names a position, so the next fetch of its reader waits.
    #[test]
    fn an_answer_with_the_other_daemon_line_alone_names_its_cursor() {
        let raw = r#"[{"event":"other_daemon","cursor":"000000000000001f.0"}]"#;
        let entries = serde_json::from_str(raw).expect("a poll answers an array");
        let result = super::fetch_result(entries);
        assert!(result.other_daemon, "{result:?}");
        assert!(
            result.messages.is_empty(),
            "the line is no message: {result:?}"
        );
        let current = result.current_cursor.map(|cursor| cursor.to_string());
        assert_eq!(current.as_deref(), Some("000000000000001f.0"), "{result:?}");
    }
}

fn ipc_state_merge_result(raw: &str) -> Result<CallToolResult, McpError> {
    let parsed: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| McpError::internal_error(format!("parse merge reply: {error}"), None))?;
    if parsed.get("ok").and_then(serde_json::Value::as_bool) == Some(false) {
        let message = parsed
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("state merge failed");
        if parsed.get("reason").is_some() {
            return Err(McpError::invalid_params(message.to_owned(), Some(parsed)));
        }
        return Err(McpError::internal_error(message.to_owned(), None));
    }
    ok_json(parsed)
}

#[cfg(test)]
mod a2a_call_params_tests {
    use habilis_network::protocol::MeshId;
    use serde_json::json;

    use super::{A2aCallArgs, a2a_call_params};

    fn args(value: serde_json::Value) -> A2aCallArgs {
        serde_json::from_value(value).expect("the test args are well formed")
    }

    #[test]
    fn a_send_message_without_text_is_refused_and_hints_get_task_when_a_task_id_came() {
        let mesh = MeshId::from("test");
        let error = a2a_call_params(&mesh, &args(json!({ "to": "worker" })))
            .expect_err("a blank task leg is never sent");
        assert!(error.message.contains("`text`"), "{}", error.message);
        let hinted = a2a_call_params(
            &mesh,
            &args(json!({ "to": "worker", "task_id": "8881d618-5743-4c4b-ba68-7eb51c91f4ed" })),
        )
        .expect_err("a task id alone opens no leg");
        assert!(
            hinted.message.contains("GetTask"),
            "a model that only gave a task id most likely meant to read it: {}",
            hinted.message
        );
    }

    #[test]
    fn approve_beside_raw_params_is_refused() {
        let error = a2a_call_params(
            &MeshId::from("test"),
            &args(json!({
                "to": "worker",
                "task_id": "8881d618-5743-4c4b-ba68-7eb51c91f4ed",
                "approve": true,
                "params": { "message": { "role": "ROLE_USER" } },
            })),
        )
        .expect_err("the raw params would carry no approval");
        assert!(error.message.contains("`approve`"), "{}", error.message);
    }

    #[test]
    fn the_text_sugar_builds_an_a2a_message() {
        let params = a2a_call_params(
            &MeshId::from("test"),
            &args(json!({ "to": "worker", "text": "compute 10!", "label": "10!", "params": {} })),
        )
        .expect("text is a complete brief");
        assert!(
            params["message"]["messageId"].is_string(),
            "the server mints the message id the model would get wrong: {params}"
        );
    }
}
