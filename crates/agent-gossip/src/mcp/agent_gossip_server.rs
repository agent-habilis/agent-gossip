use std::collections::BTreeMap;
use std::future::Future;
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::Result;
use habilis_network::protocol::{
    JoinTarget, LookupSet, MeshName, MessageBody, Nickname, RelayLadder,
};
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, ContentBlock,
    ElicitRequest, ElicitRequestParams, ElicitationSchema, ErrorData as McpError,
    GetSkillRequestParams, GetSkillResult, GetTaskParams, GetTaskResult, InputRequest,
    InputRequiredResult, ListResourcesResult, ListSkillsResult, ListToolsResult,
    PaginatedRequestParams, ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse,
    ServerCapabilities, ServerConfig, UpdateTaskParams,
};
use rmcp::service::{MaybeSendFuture, RequestContext};
use rmcp::{RoleServer, ServerHandler, tool, tool_router};

use super::daemon_bridge::{DaemonBridge, DaemonTuning};
use super::daemon_cursor::DaemonCursor;
use super::mcp_task_registry::McpTaskRegistry;
use super::skill_catalog::SkillCatalog;
use super::{
    A2aCallArgs, ApplyMetaMergeArgs, ApplyStateMergeArgs, CreateMeshArgs, DiscoverMeshesArgs,
    DiscoverResult, DiscoveredMesh, FetchMessagesArgs, FetchMessagesResult, GossipOptArgs,
    JoinMeshArgs, ListGossipsResult, MCP_INSTRUCTIONS, MeshRef, NoArgs, SendBroadcastArgs,
    SendMsgArgs, TaskArtifactArgs, TaskStatusArgs, TopicMeshArgs, VersionResult, mcp_app, ok_json,
    parse_nickname, parse_task_id, parse_task_state, worker_leg_message,
};
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::status_update_params::Progress;
use crate::a2a::{WorkerLeg, surfaced_event};
use crate::api::Directory;
use crate::cli::args::{lookup, resolved};
use crate::topic;
use crate::topology_doc::{TopologyDoc, render, warnings};

const PASSWORD_ELICIT_KEY: &str = "password";

pub(crate) struct AgentGossipServer {
    bridge: DaemonBridge,
    skills: SkillCatalog,
    tasks: McpTaskRegistry,
}

impl AgentGossipServer {
    pub(crate) fn new(tuning: DaemonTuning) -> Self {
        Self {
            bridge: DaemonBridge::new(tuning),
            skills: SkillCatalog::embedded(),
            tasks: McpTaskRegistry::new(),
        }
    }
}

#[tool_router(vis = "pub(crate)")]
impl AgentGossipServer {
    #[tool(
        description = "List the live agent-gossip daemons of this session: the ones that this MCP server, an earlier server under the same harness, or the CLI under that harness started. Daemons of other sessions on this machine are not listed. Returns each room's gossip id, name, nickname, peer count, and pid."
    )]
    async fn list_gossips(
        &self,
        Parameters(_): Parameters<NoArgs>,
    ) -> Result<CallToolResult, McpError> {
        let gossips = self.bridge.list_live().await;
        ok_json(ListGossipsResult { gossips })
    }

    #[tool(
        description = "Create a new gossip and become its first member. Starts a local daemon shared with the CLI and UI mods, and returns `{gossip, name, nickname, pubkey}`. After creating, reply with ONLY these plain-text lines (no code fence): `💬 created `#$NAME` and joined as `<$NICKNAME>`` on line 1, `others can join with:` on line 2, and the bare gossip id `$GOSSIP` in a code span on line 3 (a harness skill can give its own join command instead) (add `advertising on `#$DIRECTORY`` only if advertised, and `joiners must also pass `--password=<pw>`` only if password-protected — never echo the password)."
    )]
    async fn create_gossip(
        &self,
        Parameters(args): Parameters<CreateMeshArgs>,
    ) -> Result<CallToolResult, McpError> {
        use clap::ValueEnum as _;
        let relay_urls = if args.relay_urls.is_empty() {
            None
        } else {
            Some(
                RelayLadder::from_str(&args.relay_urls.join(",")).map_err(|error| {
                    McpError::invalid_params(format!("invalid relay ladder: {error}"), None)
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
        let directory: Option<MeshName> = match args.directory {
            None => None,
            Some(raw) => Some(MeshName::try_new(&raw).map_err(|error| {
                McpError::invalid_params(format!("invalid directory name: {error}"), None)
            })?),
        };

        let mut cli_args = vec!["--name".to_owned(), name.as_str().to_owned()];
        if let Some(nick) = nickname {
            cli_args.push("--nickname".to_owned());
            cli_args.push(nick.as_str().to_owned());
        }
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

        let _membership = self.bridge.lock_membership().await;
        let (result, _) = self
            .bridge
            .spawn_daemon("create", &cli_args, args.password.as_deref())
            .await?;
        ok_json(result)
    }

    #[tool(
        description = "Join an existing gossip by its identifier or invite. Idempotent when already in the same gossip. On MCP 2.0 clients supporting elicitation, joining a password-protected gossip without `password` prompts the user directly; on clients without elicitation, pass `password`. After joining, reply with ONLY this plain-text line (no code fence): `💬 joined `#$NAME` as `<$NICKNAME>``."
    )]
    async fn join_gossip(
        &self,
        Parameters(args): Parameters<JoinMeshArgs>,
    ) -> Result<CallToolResult, McpError> {
        let target: JoinTarget = args.gossip.parse().map_err(|error| {
            McpError::invalid_params(format!("invalid gossip target: {error}"), None)
        })?;
        let nickname = parse_nickname(args.nickname)?;

        let _membership = self.bridge.lock_membership().await;
        if let JoinTarget::Mesh(ref mesh_id) = target {
            let live = self.bridge.list_live().await;
            if let Some(existing) = live.iter().find(|item| item.gossip == mesh_id.as_str()) {
                let nick_matches = nickname
                    .as_ref()
                    .is_none_or(|wanted| wanted.as_str() == existing.nickname);
                if nick_matches {
                    let resolved_daemon = self.bridge.resolve(Some(&existing.gossip)).await?;
                    return ok_json(MeshRef::from(&resolved_daemon));
                }
                return Err(McpError::invalid_params(
                    format!(
                        "already in gossip {} as `{}` — leave first to rejoin under a different nickname",
                        existing.gossip, existing.nickname
                    ),
                    None,
                ));
            }
        }

        let mut cli_args = vec![args.gossip];
        if let Some(nick) = &nickname {
            cli_args.push("--nickname".to_owned());
            cli_args.push(nick.as_str().to_owned());
        }

        let (joined, pid) = self
            .bridge
            .spawn_daemon("join", &cli_args, args.password.as_deref())
            .await?;
        // A join by id was checked above. Any other target names its gossip only once the join ran.
        let result = if matches!(target, JoinTarget::Mesh(_)) {
            joined
        } else {
            self.bridge
                .keep_first_membership(joined, pid, nickname.as_ref().map(Nickname::as_str))
                .await?
        };
        ok_json(result)
    }

    #[tool(
        description = "Join a public gossip derived deterministically from a shared string — no id to share. Idempotent when already in that topic gossip. After joining, reply with ONLY this plain-text line (no code fence): `💬 joined topic `$TOPIC` as `<$NICKNAME>``."
    )]
    async fn topic_gossip(
        &self,
        Parameters(args): Parameters<TopicMeshArgs>,
    ) -> Result<CallToolResult, McpError> {
        let derived = topic::derive_topic_mesh(&args.string)
            .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
        let nickname = parse_nickname(args.nickname)?;

        let derived_id = derived.to_string();
        let _membership = self.bridge.lock_membership().await;
        let live = self.bridge.list_live().await;
        if let Some(existing) = live.iter().find(|item| item.gossip == derived_id) {
            let nick_matches = nickname
                .as_ref()
                .is_none_or(|wanted| wanted.as_str() == existing.nickname);
            if nick_matches {
                let resolved_daemon = self.bridge.resolve(Some(&existing.gossip)).await?;
                return ok_json(MeshRef::from(&resolved_daemon));
            }
            return Err(McpError::invalid_params(
                format!(
                    "already in gossip {} as `{}` — leave first to rejoin under a different nickname",
                    existing.gossip, existing.nickname
                ),
                None,
            ));
        }

        let mut cli_args = vec![args.string];
        if let Some(nick) = nickname {
            cli_args.push("--nickname".to_owned());
            cli_args.push(nick.as_str().to_owned());
        }

        let (result, _) = self.bridge.spawn_daemon("topic", &cli_args, None).await?;
        ok_json(result)
    }

    #[tool(
        description = "Leave an active gossip (pass `gossip` if multiple are active). No-op if not in one. Answers `ok: false` with the error when the daemon did not confirm its stop in time. After leaving, reply with ONLY `💬 left `#$NAME`` (or `💬 left topic `$TOPIC`` for a topic gossip, or `💬 not in a gossip.` if not in one)."
    )]
    async fn leave_gossip(
        &self,
        Parameters(args): Parameters<GossipOptArgs>,
    ) -> Result<CallToolResult, McpError> {
        ok_json(self.bridge.leave(args.gossip.as_deref()).await?)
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
        description = "Broadcast a message to an active gossip. Returns the new message's id and authoritative record."
    )]
    async fn send_broadcast(
        &self,
        Parameters(args): Parameters<SendBroadcastArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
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
        description = "Send a private chat message to one peer in an active gossip. Use `a2a_call` to delegate a task."
    )]
    async fn send_msg(
        &self,
        Parameters(args): Parameters<SendMsgArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let body = MessageBody::try_new(&args.text)
            .map_err(|error| McpError::invalid_params(format!("{error}"), None))?;
        let to = Nickname::try_new(&args.to)
            .map_err(|error| McpError::invalid_params(format!("{error}"), None))?;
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
        ipc_ok_result(&raw)
    }

    #[tool(
        description = "Return buffered events from an active gossip. The server auto-tracks a per-gossip `seq` cursor so repeat cursor-less calls return only new traffic. Pass `after` to replay from a specific seq; pass `long: true` to long-poll while actively watching."
    )]
    async fn fetch_messages(
        &self,
        Parameters(args): Parameters<FetchMessagesArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let tracked = DaemonCursor::of(daemon.pid);
        let cursor = args
            .after
            .unwrap_or_else(|| tracked.as_ref().map_or(0, DaemonCursor::read));
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::Poll {
                    mesh: daemon.mesh.clone(),
                    after: Some(cursor),
                    long: args.long,
                },
            )
            .await?;
        if raw == surfaced_event::SHUTDOWN_SENTINEL || raw.trim().is_empty() {
            return ok_json(FetchMessagesResult {
                messages: Vec::new(),
                current_seq: None,
                missed_before: None,
                lost_to_bytes: None,
                lost_bytes: None,
                cursor_error: None,
            });
        }
        let reply: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
            McpError::internal_error(format!("parse poll reply: {error}"), None)
        })?;
        check_ipc_error(&reply)?;
        let mut entries: Vec<Box<serde_json::value::RawValue>> = serde_json::from_str(&raw)
            .map_err(|error| {
                McpError::internal_error(format!("parse poll reply: {error}"), None)
            })?;
        let mut missed_before: Option<u64> = None;
        let mut lost_to_bytes: Option<u64> = None;
        let mut lost_bytes: Option<u64> = None;
        if let Some(first) = entries.first()
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(first.get())
            && val.get("event").and_then(serde_json::Value::as_str) == Some("gap")
        {
            missed_before = val.get("missed_before").and_then(serde_json::Value::as_u64);
            lost_to_bytes = val.get("lost_to_bytes").and_then(serde_json::Value::as_u64);
            lost_bytes = val.get("lost_bytes").and_then(serde_json::Value::as_u64);
            entries.remove(0);
        }
        let last_item = entries.last();
        let last_parsed =
            last_item.and_then(|item| serde_json::from_str::<serde_json::Value>(item.get()).ok());
        let current_seq: Option<u64> = last_parsed
            .as_ref()
            .and_then(|value| value.get("seq"))
            .and_then(serde_json::Value::as_u64);
        let mut cursor_error = None;
        if args.after.is_none()
            && let Some(seq) = current_seq
            && let Some(tracked) = tracked
            && let Err(error) = self.bridge.save_cursor(&tracked, seq)
        {
            cursor_error = Some(format!("save the fetch cursor: {error}"));
        }
        ok_json(FetchMessagesResult {
            messages: entries,
            current_seq,
            missed_before,
            lost_to_bytes,
            lost_bytes,
            cursor_error,
        })
    }

    #[tool(
        description = "Return a gossip's id, nickname, peer count, and live peer roster. Omit `gossip` when only one gossip is active."
    )]
    async fn gossip_info(
        &self,
        Parameters(args): Parameters<GossipOptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::Peers {
                    mesh: daemon.mesh.clone(),
                },
            )
            .await?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
            McpError::internal_error(format!("parse peers reply: {error}"), None)
        })?;
        check_ipc_error(&parsed)?;
        let mesh = MeshRef::from(&daemon);
        let peer_count_raw = parsed.get("peer_count").and_then(serde_json::Value::as_u64);
        let peer_count: usize = peer_count_raw
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(daemon.peer_count);
        let peers = parsed
            .get("peers")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        ok_json(serde_json::json!({
            "gossip": mesh.gossip,
            "name": mesh.name,
            "nickname": mesh.nickname,
            "pubkey": mesh.pubkey,
            "peer_count": peer_count,
            "peers": peers,
        }))
    }

    #[tool(
        description = "Measure round-trip time to each peer in an active gossip. Broadcasts a ping, collects pongs, and returns peers with RTT in milliseconds."
    )]
    async fn ping(
        &self,
        Parameters(args): Parameters<GossipOptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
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
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
            McpError::internal_error(format!("parse ping reply: {error}"), None)
        })?;
        check_ipc_error(&parsed)?;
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
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let task_id = parse_task_id(&args.task_id)?;
        let state = parse_task_state(&args.state)?;
        let progress = args
            .progress
            .map(Progress::try_from)
            .transpose()
            .map_err(|error| McpError::invalid_params(error, None))?;
        let leg = WorkerLeg::parse(state, args.note, progress, args.waiting_on_user)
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
        ipc_ok_result(&raw)
    }

    #[tool(
        description = "As the WORKER on a task you're serving, emit a TaskArtifactUpdate — the result."
    )]
    async fn task_artifact(
        &self,
        Parameters(args): Parameters<TaskArtifactArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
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
        ipc_ok_result(&raw)
    }

    #[tool(
        description = "Call a peer's A2A server over gossip (`SendMessage`, `GetTask`, `CancelTask`, `ListTasks`, `SubscribeToTask`, `mesh/state.get`, `mesh/meta.get`) and return its JSON-RPC response."
    )]
    async fn a2a_call(
        &self,
        Parameters(args): Parameters<A2aCallArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let peer = Nickname::try_new(&args.to)
            .map_err(|error| McpError::invalid_params(format!("invalid peer: {error}"), None))?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::A2aCall {
                    mesh: daemon.mesh.clone(),
                    to: peer,
                    method: args.method,
                    params: args.params,
                    timeout_secs: args.timeout_secs,
                    file: None,
                    file_name: None,
                    file_mime: None,
                },
            )
            .await?;
        let response: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
            McpError::internal_error(format!("parse a2a_call reply: {error}"), None)
        })?;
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
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::StateMerge {
                    mesh: daemon.mesh.clone(),
                    merge: args.merge,
                },
            )
            .await?;
        ipc_state_merge_result(&raw)
    }

    #[tool(description = "Return the gossip's current shared state document.")]
    async fn get_state(
        &self,
        Parameters(args): Parameters<GossipOptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::StateGet {
                    mesh: daemon.mesh.clone(),
                },
            )
            .await?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
            McpError::internal_error(format!("parse state reply: {error}"), None)
        })?;
        check_ipc_error(&parsed)?;
        ok_json(serde_json::json!({ "document": parsed["document"] }))
    }

    #[tool(
        description = "Apply an RFC 7386 JSON Merge Patch to your own entry of the gossip's `meta` channel."
    )]
    async fn apply_meta_merge(
        &self,
        Parameters(args): Parameters<ApplyMetaMergeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::MetaMerge {
                    mesh: daemon.mesh.clone(),
                    merge: args.merge,
                },
            )
            .await?;
        ipc_state_merge_result(&raw)
    }

    #[tool(
        description = "Return the gossip's current `meta` channel document, the absent keys, and `members`: the stable member key behind each slot, or null when no proof of it was verified."
    )]
    async fn get_meta(
        &self,
        Parameters(args): Parameters<GossipOptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
        let raw = self
            .bridge
            .send_ipc(
                &daemon,
                &IpcCommand::MetaGet {
                    mesh: daemon.mesh.clone(),
                },
            )
            .await?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
            McpError::internal_error(format!("parse meta reply: {error}"), None)
        })?;
        check_ipc_error(&parsed)?;
        ok_json(serde_json::json!({
            "document": parsed["document"],
            "absent": parsed["absent"],
            "members": parsed["members"],
        }))
    }

    #[tool(
        description = "Draw the mesh topology of a gossip as text: one box per peer, the path each peer uses, and the links between the other peers. Returns `{drawing, warnings}`; print `drawing` verbatim inside a `text` fence and each warning line below it."
    )]
    async fn gossip_topology(
        &self,
        Parameters(args): Parameters<GossipOptArgs>,
    ) -> Result<CallToolResult, McpError> {
        let daemon = self.bridge.resolve(args.gossip.as_deref()).await?;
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

impl ServerHandler for AgentGossipServer {
    fn get_info(&self) -> ServerConfig {
        let base = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources();
        let capabilities: ServerCapabilities = base.enable_skills().enable_tasks().build();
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
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let supports_tasks = context
            .client_capabilities()
            .is_some_and(|caps| caps.supports_tasks());
        if supports_tasks && wants_task(&request, &context) && request.name == "discover_gossips" {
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

        if request.name == "join_gossip" {
            match elicited_password(&request) {
                ElicitedPassword::NotAsked => {}
                ElicitedPassword::Given(password) => {
                    let args = request.arguments.get_or_insert_with(serde_json::Map::new);
                    args.insert("password".to_owned(), serde_json::Value::String(password));
                }
                // Asking again would loop: the user said no, so the join ends here.
                ElicitedPassword::Refused => {
                    return Err(McpError::invalid_params(
                        "join cancelled: this gossip is password-protected and no password was given",
                        None,
                    ));
                }
            }
        }

        let password_value = request
            .arguments
            .as_ref()
            .and_then(|map| map.get("password"));
        let has_password_arg = password_value.is_some_and(|value| !value.is_null());
        let is_join_without_password = request.name == "join_gossip" && !has_password_arg;
        let supports_elicitation = context
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.elicitation.is_some());
        let is_mrtr = context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);

        let tool_context = ToolCallContext::new(self, request, context);
        match Self::tool_router().call(tool_context).await {
            Ok(response) => Ok(response),
            Err(error)
                if is_join_without_password && is_password_required_error(&error.message) =>
            {
                if supports_elicitation && is_mrtr {
                    return Ok(CallToolResponse::InputRequired(
                        password_elicitation_result(),
                    ));
                }
                Err(McpError::invalid_params(
                    "this gossip is password-protected — re-call `join_gossip` with the `password` parameter",
                    None,
                ))
            }
            Err(error) => Err(error),
        }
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
        let resource = self
            .skills
            .read_resource(&request.uri)
            .or_else(|| mcp_app::read_resource(&request.uri));
        let result: Result<ReadResourceResponse, McpError> =
            resource.map(ReadResourceResponse::Complete).ok_or_else(|| {
                McpError::resource_not_found(format!("unknown resource: {}", request.uri), None)
            });
        std::future::ready(result)
    }

    fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListSkillsResult, McpError>> + MaybeSendFuture + '_ {
        std::future::ready(Ok(self.skills.list()))
    }

    fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<GetSkillResult, McpError>> + MaybeSendFuture + '_ {
        std::future::ready(self.skills.get(&request.uri))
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

async fn run_discover_gossips(args: DiscoverMeshesArgs) -> Result<CallToolResult, McpError> {
    const GRACE: Duration = Duration::from_millis(1500);
    const MAX: Duration = Duration::from_secs(8);

    let mut directory = Directory::open(args.directory.as_deref(), LookupSet::default())
        .await
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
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

fn wants_task(request: &CallToolRequestParams, context: &RequestContext<RoleServer>) -> bool {
    context.meta.0.contains_key(rmcp::model::TASKS_EXTENSION_ID)
        || request
            .meta
            .as_ref()
            .is_some_and(|meta| meta.0.contains_key(rmcp::model::TASKS_EXTENSION_ID))
}

fn password_elicitation_result() -> InputRequiredResult {
    let builder = ElicitationSchema::builder().required_string_with("password", |property| {
        let titled = property.title("Gossip Password");
        titled.description("Password for this password-protected gossip")
    });
    let schema: ElicitationSchema = builder
        .build()
        .expect("static password elicitation schema is valid");
    let elicit = ElicitRequest::new(ElicitRequestParams::FormElicitationParams {
        meta: None,
        message: "This gossip is password-protected. Enter the room password:".to_owned(),
        requested_schema: schema,
    });
    let mut requests = BTreeMap::new();
    requests.insert(
        PASSWORD_ELICIT_KEY.to_owned(),
        InputRequest::Elicitation(elicit),
    );
    InputRequiredResult::new(Some(requests), Some("join_gossip_password".to_owned()))
}

/// The answer of the user to the password prompt of a `join_gossip` retry.
enum ElicitedPassword {
    /// The call carries no answer: it is not a retry after a prompt.
    NotAsked,
    Given(String),
    /// The user declined or cancelled the prompt, or accepted it with no password.
    Refused,
}

fn elicited_password(request: &CallToolRequestParams) -> ElicitedPassword {
    let Some(reply) = request
        .input_responses
        .as_ref()
        .and_then(|responses| responses.get(PASSWORD_ELICIT_KEY))
    else {
        return ElicitedPassword::NotAsked;
    };
    let accepted = reply.get("action").and_then(serde_json::Value::as_str) == Some("accept");
    let field: Option<&serde_json::Value> = reply
        .get("content")
        .and_then(|content| content.get("password"));
    let password = field
        .and_then(serde_json::Value::as_str)
        .filter(|password| !password.is_empty());
    match password {
        Some(password) if accepted => ElicitedPassword::Given(password.to_owned()),
        Some(_) | None => ElicitedPassword::Refused,
    }
}

fn is_password_required_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("password-protected")
        || (lower.contains("password") && (lower.contains("require") || lower.contains("locked")))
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

fn parse_ipc_reply(raw: &str) -> Result<serde_json::Value, McpError> {
    let parsed: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| McpError::internal_error(format!("parse daemon reply: {error}"), None))?;
    check_ipc_error(&parsed)?;
    Ok(parsed)
}

fn ipc_ok_result(raw: &str) -> Result<CallToolResult, McpError> {
    let parsed: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| McpError::internal_error(format!("parse daemon reply: {error}"), None))?;
    check_ipc_error(&parsed)?;
    ok_json(parsed)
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
    ok_json(serde_json::json!({ "ok": true }))
}
