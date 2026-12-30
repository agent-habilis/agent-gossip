//! A terminal UI library where components are native Rust generators. Each
//! `yield` is the current view of the component. The runtime patches the tree
//! with it, and writes only the terminal cells that changed. A render that
//! reads a [`Signal`] runs again when the signal changes.
//!
//! The Rust version of the TypeScript package of the same name in
//! agent-habilis/visage. See [`component`] for how to write a component and
//! [`terminal::run`] for how to show one.

#![feature(coroutines, coroutine_trait)]

pub mod component;
pub mod component_mount;
pub mod host;
pub mod mounted;
pub mod reactive;
pub mod reconcile;
pub mod registry;
pub mod runtime;
pub mod signal;
pub mod signal_id;
pub mod signal_inner;
pub mod style;
pub mod subscriber_id;
pub mod terminal;
pub mod tui;
pub mod view;

pub use component::{ComponentBox, Instance, Step};
pub use host::Host;
pub use runtime::Runtime;
pub use signal::Signal;
pub use style::{Attrs, Color};
pub use view::{
    AlignItems, Animation, Border, DivProps, FlexDirection, FlexWrap, JustifyContent, Padding,
    Position, Side, TextProps, View, Wire,
};
