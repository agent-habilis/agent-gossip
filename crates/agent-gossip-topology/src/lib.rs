//! The full-screen view of `agent-gossip topology`.
#![feature(coroutines)]

mod graph;
mod layout;
mod mock;
mod model;
mod panels;
mod screen;
mod widgets;

pub use self::screen::show_mock;
