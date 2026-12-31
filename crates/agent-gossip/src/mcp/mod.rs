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

mod agent_gossip_server;
mod agent_meta;
mod bell_command;
mod confirming_transport;
mod create_mesh_args;
mod daemon_bridge;
mod delivery;
mod discover_meshes_args;
mod discover_result;
mod discovered_mesh;
mod join_mesh_args;
mod joined_gossip;
mod joined_room;
mod leave_result;
mod list_gossips_result;
mod mcp_app;
mod mcp_instructions;
mod mcp_task_registry;
mod not_in_mesh_error;
mod ok_json;
mod parse_nickname;
mod prompt_catalog;
mod pull_confirms;
mod run;
mod shell_word;
#[cfg(test)]
mod tests;
mod tool_error_into_mcp;
mod tool_names;
mod topic_mesh_args;
mod unread_note;
mod version_result;

pub(crate) use self::agent_gossip_server::AgentGossipServer;
pub(crate) use self::create_mesh_args::CreateMeshArgs;
pub(crate) use self::daemon_bridge::DaemonTuning;
pub(crate) use self::delivery::Delivery;
pub(crate) use self::discover_meshes_args::DiscoverMeshesArgs;
pub(crate) use self::discover_result::DiscoverResult;
pub(crate) use self::discovered_mesh::DiscoveredMesh;
pub(crate) use self::join_mesh_args::JoinMeshArgs;
pub(crate) use self::leave_result::LeaveResult;
pub(crate) use self::list_gossips_result::{GossipSummary, ListGossipsResult};
pub(crate) use self::mcp_instructions::MCP_INSTRUCTIONS;
pub(crate) use self::not_in_mesh_error::not_in_mesh_error;
pub(crate) use self::ok_json::ok_json;
pub(crate) use self::parse_nickname::parse_nickname;
pub(crate) use self::run::run;
pub(crate) use self::tool_names::tool_names;
pub(crate) use self::topic_mesh_args::TopicMeshArgs;
pub(crate) use self::version_result::VersionResult;
