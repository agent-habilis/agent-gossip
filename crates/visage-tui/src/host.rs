//! The seam between a [`View`](crate::view::View) tree and a backend. The
//! reconciler only knows these operations.

use std::rc::Rc;

use crate::view::{DivProps, TextProps, Wire};

pub trait Host {
    /// An opaque handle to a node this `Host` owns.
    type Node: Copy + Eq;

    fn create_div(&mut self, props: &DivProps) -> Self::Node;
    fn create_text(&mut self, props: &TextProps, value: &str) -> Self::Node;
    fn create_wires(&mut self, wires: &Rc<[Wire]>) -> Self::Node;
    fn create_hole(&mut self) -> Self::Node;

    fn set_text(&mut self, node: Self::Node, props: &TextProps, value: &str);
    fn set_wires(&mut self, node: Self::Node, wires: &Rc<[Wire]>);
    fn set_div_props(&mut self, node: Self::Node, props: &DivProps);

    /// Inserts `node` into `parent`'s children, immediately before
    /// `before` (`None` appends).
    fn insert(&mut self, parent: Self::Node, node: Self::Node, before: Option<Self::Node>);
    /// Removes `node` from wherever it currently is, with all below it — self-locating,
    /// like the DOM's. The handles of what it removes are dead.
    fn remove(&mut self, node: Self::Node);
    /// Removes every child of `parent` in one op, as [`remove`](Self::remove) does.
    fn clear(&mut self, parent: Self::Node);

    fn next_sibling(&self, node: Self::Node) -> Option<Self::Node>;
    fn first_child(&self, parent: Self::Node) -> Option<Self::Node>;
}
