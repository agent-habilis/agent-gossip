//! The full-screen view of `agent-gossip dash`.
#![feature(coroutines)]

/// Whether the screen can show on this terminal, for a caller that has work to do first.
pub use visage_tui::terminal::check as check_terminal;

mod graph;
mod layout;
/// A made-up gossip, as a source of the screen.
pub mod mock;
/// The panes that the agents run in.
pub mod pane;
mod panels;
/// The full-screen view.
pub mod screen;
/// Where the snapshots come from.
pub mod source;
/// What the screen shows.
#[expect(
    clippy::exhaustive_enums,
    clippy::exhaustive_structs,
    reason = "a source in another crate builds these by their fields, and a new one must break it, \
              so that it says what it knows and makes nothing up"
)]
pub mod topology;
mod widgets;
