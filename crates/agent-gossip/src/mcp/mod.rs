//! MCP (Model Context Protocol 2026-07-28) server mode.
//!
//! Runs as a stdio JSON-RPC server that AI clients (Claude Code, Claude
//! Desktop, Antigravity, Pi, Codex, Cursor) spawn as a child process.
//! Delegates to the local detached `agent-gossip` daemon(s) over Unix IPC
//! so CLI, MCP, Claude Code Mods, and Antigravity Sidecars share the same
//! live rooms.
//!
//! Exposes twenty-two tools:
//!
//! - `list_gossips`
//! - `open_inbox`
//! - `create_gossip`
//! - `join_gossip`
//! - `topic_gossip`
//! - `discover_gossips`
//! - `leave_gossip`
//! - `send_broadcast`
//! - `send_msg`
//! - `a2a_call`
//! - `task_status`
//! - `task_artifact`
//! - `fetch_messages`
//! - `apply_state_merge`
//! - `get_state`
//! - `apply_meta_merge`
//! - `get_meta`
//! - `gossip_topology`
//! - `gossip_info`
//! - `ping`
//! - `gossip_version`
//! - `gossip_manual`

mod a2a_call_args;
mod agent_gossip_server;
mod agent_meta;
mod apply_meta_merge_args;
mod apply_state_merge_args;
mod bell_command;
mod blank_is_absent;
mod confirming_transport;
mod create_mesh_args;
mod daemon_bridge;
mod default_a2a_timeout_secs;
mod delivery;
mod discover_meshes_args;
mod discover_result;
mod discovered_mesh;
mod fetch_messages_args;
mod fetch_messages_result;
mod join_mesh_args;
mod joined_gossip;
mod joined_room;
mod leave_result;
mod list_gossips_result;
mod mcp_app;
mod mcp_instructions;
mod mcp_task_registry;
mod mesh_ref;
mod no_args;
mod not_in_mesh_error;
mod object_arg;
mod ok_json;
mod parse_nickname;
mod parse_state_file;
mod parse_task_id;
mod parse_task_state;
mod prompt_catalog;
mod pull_confirms;
mod run;
mod send_broadcast_args;
mod send_msg_args;
mod shell_word;
mod task_artifact_args;
mod task_status_args;
#[cfg(test)]
mod tests;
mod tool_names;
mod topic_mesh_args;
mod unread_note;
mod version_result;
mod worker_leg_message;

pub(crate) use self::a2a_call_args::A2aCallArgs;
pub(crate) use self::agent_gossip_server::AgentGossipServer;
pub(crate) use self::apply_meta_merge_args::ApplyMetaMergeArgs;
pub(crate) use self::apply_state_merge_args::ApplyStateMergeArgs;
pub(crate) use self::create_mesh_args::CreateMeshArgs;
pub(crate) use self::daemon_bridge::DaemonTuning;
pub(crate) use self::default_a2a_timeout_secs::default_a2a_timeout_secs;
pub(crate) use self::delivery::Delivery;
pub(crate) use self::discover_meshes_args::DiscoverMeshesArgs;
pub(crate) use self::discover_result::DiscoverResult;
pub(crate) use self::discovered_mesh::DiscoveredMesh;
pub(crate) use self::fetch_messages_args::FetchMessagesArgs;
pub(crate) use self::fetch_messages_result::FetchMessagesResult;
pub(crate) use self::join_mesh_args::JoinMeshArgs;
pub(crate) use self::leave_result::LeaveResult;
pub(crate) use self::list_gossips_result::{GossipSummary, ListGossipsResult};
pub(crate) use self::mcp_instructions::MCP_INSTRUCTIONS;
pub(crate) use self::mesh_ref::MeshRef;
pub(crate) use self::no_args::NoArgs;
pub(crate) use self::not_in_mesh_error::not_in_mesh_error;
pub(crate) use self::ok_json::ok_json;
pub(crate) use self::parse_nickname::{parse_nickname, parse_peer};
pub(crate) use self::parse_state_file::parse_state_file;
pub(crate) use self::parse_task_id::parse_task_id;
pub(crate) use self::parse_task_state::parse_task_state;
pub(crate) use self::run::run;
pub(crate) use self::send_broadcast_args::SendBroadcastArgs;
pub(crate) use self::send_msg_args::SendMsgArgs;
pub(crate) use self::task_artifact_args::TaskArtifactArgs;
pub(crate) use self::task_status_args::TaskStatusArgs;
pub(crate) use self::tool_names::tool_names;
pub(crate) use self::topic_mesh_args::TopicMeshArgs;
pub(crate) use self::version_result::VersionResult;
pub(crate) use self::worker_leg_message::worker_leg_message;
