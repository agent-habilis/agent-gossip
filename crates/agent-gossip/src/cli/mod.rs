//! The `agent-gossip` command-line interface: the clap-derived argument shape
//! lives in [`args`], the `discover` JSON stream in [`discover`], and the
//! per-subcommand handlers + [`dispatch`](fn@dispatch) here. `lib.rs::run_cli` parses
//! argv and calls `dispatch`; each handler is the thin glue between the
//! parsed args and the daemon / IPC / api layers it drives.

pub(crate) use self::args::Cli;
pub(crate) use self::dispatch::dispatch;

mod a2a;
mod a2a_call_request;
mod a2a_call_sugar;
mod a2a_discover;
mod advertised_file_name;
pub(crate) mod agent;
#[expect(
    dead_code,
    reason = "step 2 of the shell-free commands adds the callers"
)]
mod agent_pid;
pub(crate) mod args;
pub(crate) mod bell;
mod create;
mod detach_if_owned;
mod detached_stdio;
mod discover;
mod discovery;
mod dispatch;
mod doctor;
mod finish_send;
mod info_response;
mod install_tuning;
mod invite;
mod join;
mod meta;
mod msg_response;
mod parse_merge;
mod parse_ttl;
mod password_flag;
mod peers;
mod ping;
mod plug;
mod poll;
mod print_ready_identity;
mod ready_state_file;
mod reply;
mod run_session;
mod send;
mod session;
mod signal;
mod state;
mod target;
#[cfg(test)]
mod tests;
mod topic;
mod topology_cmd;
