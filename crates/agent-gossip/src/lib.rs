//! `agent-gossip` — a mesh for AI agents.
//!
//! This crate ships as **both** a binary (the `agent-gossip`
//! CLI / MCP server) and a library. The binary is a thin shim over
//! [`run_cli`](fn@run_cli); library consumers embed a mesh in-process via the
//! [`api`] module.
//!
//! ## The library API
//!
//! The public surface is deliberately tiny and **iroh-free**: the
//! [`api::MeshSession`] facade owns the event loop as an in-process
//! `tokio` task (no subprocess, no Unix-socket IPC) and hands back only
//! the protocol value types re-exported below. iroh version bumps stay
//! an internal detail.
//!
//! ```no_run
//! use agent_gossip::api::{JoinConfig, MeshSession};
//! use agent_gossip::MessageBody;
//!
//! # async fn run() -> anyhow::Result<()> {
//! let session = MeshSession::join(JoinConfig::new("<hash>".parse()?)).await?;
//! let mut rx = session.messages();
//! session.broadcast(MessageBody::try_new("hello")?).await?;
//! while let Ok(msg) = rx.recv().await {
//!     println!("{} : {}", msg.author, msg.body);
//! }
//! session.leave().await?;
//! # Ok(())
//! # }
//! ```

// A browser has no clock in `std`: see `disallowed-types` in clippy.toml.
#![cfg_attr(target_family = "wasm", deny(clippy::disallowed_types))]
// Without `host` this is the A2A layer alone. Its user, the API of the browser client, is not
// here yet, so nothing public reaches most of it.
#![cfg_attr(
    not(feature = "host"),
    expect(
        dead_code,
        unreachable_pub,
        reason = "the browser client that runs this layer does not use it yet"
    )
)]

// A browser has no Tokio runtime: on wasm32, `tokio` is only the part of it that works there.
#[cfg(target_arch = "wasm32")]
extern crate habilis_network_browser_tokio as tokio;

// Curated public protocol surface. These types live in the engine crate
// (`habilis-network`); re-exporting them from this crate root keeps the
// externally-visible `agent_gossip::` API stable across the engine split.
pub use habilis_network::embed::{Lane, Reach, RosterEntry, RosterSnapshot};
pub use habilis_network::protocol::{
    BodyError, Channel, IdError, JoinTarget, LookupSet, MeshId, MeshIdError, MeshName, Message,
    MessageBody, MessageId, MessageKind, NameError, Nickname, NicknameError, PresenceSubtype,
    RelayList, RelayListError, RelaySelection,
};
// Wire/runtime constants the external test + bench crates assert against; the
// rest of `util::consts` stays engine-internal.
pub use habilis_network::util::consts::{
    MAX_LOGICAL_BODY_BYTES, MAX_MESSAGE_SIZE, MAX_SHARD_TOTAL,
};
#[cfg(feature = "host")]
pub use habilis_network::util::logging::LogSink;
pub use habilis_network::util::mesh_prefix;

pub use self::a2a::surfaced_event::SurfacedEvent;
pub use self::a2a::{TaskId, TaskState};
pub use self::emission::{event_json, surfaced_event_json};
// The `api::MeshSession::peers` / `ping` return types. Iroh-free by
// construction (nicknames, counts, and two field-less enums), so re-exporting
// them keeps the roster readable without widening the surface.
pub use self::output_event::{
    CheckinNotice, GapNotice, LegNews, OutputEvent, OverdueNotice, PingPeer, TaskGoneReason,
};

// Application-layer modules. The engine modules (protocol, gossip, daemon,
// …) live in the `habilis-network` crate; this crate re-exports the
// curated public protocol surface from there above. `a2a` is public on
// purpose — it is the agent-communication data model both bindings (gossip,
// local JSON-RPC) share, and embedders speak it directly.
/// The A2A data model and the gossip binding that carries it.
pub mod a2a;
#[cfg(feature = "host")]
pub(crate) mod cli;
pub(crate) mod emission;
#[cfg(feature = "host")]
pub(crate) mod mcp;
/// The typed events a daemon writes to its `--output json` stream.
pub mod output_event;
pub(crate) mod policy;
pub(crate) mod topic;
pub(crate) mod topology_doc;
#[cfg(feature = "host")]
pub(crate) mod tunnel;

#[cfg(feature = "host")]
pub mod api;
#[cfg(feature = "host")]
/// Roster and health values that `status` and `doctor` report.
pub mod status;

// Feature-gated test-support API, outside the supported surface. These shims expose the engine's
// internals to the crate's own bench, adversarial and test-fixture suites. See harness/mod.rs.
#[cfg(any(feature = "bench", feature = "adversarial", feature = "test-node"))]
pub mod harness;

#[cfg(feature = "host")]
pub use self::app_log_pins::APP_LOG_PINS;
#[cfg(feature = "host")]
pub use self::cli_command::cli_command;
#[cfg(feature = "host")]
pub use self::ensure_mesh_runtime_dir::ensure_mesh_runtime_dir;
#[cfg(feature = "host")]
pub use self::ensure_runtime_base::ensure_runtime_base;
#[cfg(feature = "host")]
pub use self::flush_log_if_pending::flush_log_if_pending;
#[cfg(feature = "host")]
pub use self::install_log_sink::install_log_sink;
#[cfg(feature = "host")]
pub use self::log_filter::log_filter;
#[cfg(feature = "host")]
pub(crate) use self::register_build_version::register_build_version;
#[cfg(feature = "host")]
pub(crate) use self::register_client_identity::register_client_identity;
#[cfg(feature = "host")]
pub use self::run_cli::run_cli;
#[cfg(feature = "host")]
pub use self::runtime_base::runtime_base;
pub use self::version::version;

#[cfg(feature = "host")]
mod app_log_pins;
#[cfg(feature = "host")]
mod cli_command;
#[cfg(feature = "host")]
mod cli_error;
#[cfg(feature = "host")]
mod ensure_mesh_runtime_dir;
#[cfg(feature = "host")]
mod ensure_runtime_base;
#[cfg(feature = "host")]
mod flush_log_if_pending;
#[cfg(feature = "host")]
mod install_log_sink;
#[cfg(feature = "host")]
mod log_filter;
#[cfg(feature = "host")]
mod private_file;
#[cfg(feature = "host")]
mod process_ref;
mod product;
#[cfg(test)]
mod property_input;
#[cfg(feature = "host")]
mod register_build_version;
#[cfg(feature = "host")]
mod register_client_identity;
#[cfg(feature = "host")]
mod run_cli;
#[cfg(feature = "host")]
mod runtime_base;
mod version;
#[cfg(feature = "host")]
pub use self::cli_error::CliError;
