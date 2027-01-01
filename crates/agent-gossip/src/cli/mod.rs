//! The `agent-gossip` command-line interface: the clap-derived argument shape
//! lives in [`args`], the `discover` JSON stream in [`discover`], and the
//! per-subcommand handlers + [`dispatch`](fn@dispatch) here. `lib.rs::run_cli` parses
//! argv and calls `dispatch`; each handler is the thin glue between the
//! parsed args and the daemon / IPC / api layers it drives.

pub(crate) use self::args::Cli;
pub(crate) use self::dispatch::dispatch;

mod a2a;
pub(crate) mod a2a_call_request;
pub(crate) mod a2a_call_sugar;
mod a2a_discover;
mod ack;
mod advertised_file_name;
pub(crate) mod agent;
mod agy_grants;
pub(crate) mod args;
mod base_check;
pub(crate) mod bell;
mod create;
pub(crate) mod daemon_ownership;
mod dashboard_cmd;
mod detach;
mod discover;
mod dispatch;
mod doctor;
mod finish_send;
mod harness_plugin;
pub(crate) mod info_response;
mod install_tuning;
mod invite;
mod join;
mod jsonc_scan;
mod jsonc_text;
mod leftovers;
pub(crate) mod live_command;
mod live_source;
mod local_gossip;
mod mcp_entry;
mod meta;
mod msg_response;
mod observe;
pub(crate) mod owned_daemon;
mod parse_merge;
mod parse_ttl;
pub(crate) mod password_flag;
mod peers;
mod ping;
pub(crate) mod plug;
pub(crate) mod plug_bin;
mod plug_lock;
mod poll;
mod presence;
mod print_ready_identity;
mod private_folder;
mod read_member;
pub(crate) mod ready_state_file;
mod reply;
mod retired_skills;
mod rex_focus;
mod run_session;
mod runtime_lock;
pub(crate) mod send;
pub(crate) mod session;
pub(crate) mod session_claim;
mod signal;
mod start_failure;
mod state;
mod state_document;
mod target;
#[cfg(test)]
mod tests;
mod topic;
mod topology_cmd;
