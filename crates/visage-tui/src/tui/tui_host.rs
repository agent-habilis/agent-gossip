//! The terminal's [`Host`] implementation — one per root, mirroring
//! `createTuiHost`. Every op is a handful of [`Arena`] pointer writes; the
//! interesting work (layout, paint, diff) lives in the sibling modules.

use std::rc::Rc;

use crate::host::Host;
use crate::tui::arena::Arena;
use crate::tui::node_id::NodeId;
use crate::tui::tag::Tag;
use crate::tui::tui_node::TuiNode;
use crate::view::{DivProps, TextProps, Wire};

#[derive(Clone, Debug)]
pub struct TuiHost {
    pub arena: Arena,
}

impl TuiHost {
    #[must_use]
    pub fn new() -> Self {
        Self {
            arena: Arena::new(),
        }
    }

    /// Creates the tree's root node — a plain box with no props of its
    /// own; layout is invoked with this as the starting frame.
    pub fn create_root(&mut self) -> NodeId {
        self.arena.create(Tag::Root)
    }
}

impl Default for TuiHost {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn apply_div_props(node: &mut TuiNode, props: &DivProps) {
    node.flex_direction = props.flex_direction;
    node.flex_wrap = props.flex_wrap;
    node.width = props.width.map_or(-1, i32::from);
    node.height = props.height.map_or(-1, i32::from);
    node.flex_grow = props.flex_grow;
    node.flex_shrink = props.flex_shrink;
    node.flex_basis = props.flex_basis;
    node.align_self = props.align_self;
    node.padding = props.padding;
    node.gap = props.gap;
    node.justify_content = props.justify_content;
    node.align_items = props.align_items;
    node.border = props.border;
    node.title.clone_from(&props.title);
    node.border_fg = props.border_fg.packed();
    node.attrs = props.attrs.bits();
    node.fg = props.fg.packed();
    node.bg = props.bg.packed();
    node.position = props.position;
    node.scroll = props.scroll;
}

impl Host for TuiHost {
    type Node = NodeId;

    fn create_div(&mut self, props: &DivProps) -> NodeId {
        let id = self.arena.create(Tag::Div);
        apply_div_props(self.arena.node_mut(id), props);
        id
    }

    fn create_text(&mut self, props: &TextProps, value: &str) -> NodeId {
        let id = self.arena.create(Tag::Text);
        self.set_text(id, props, value);
        id
    }

    fn create_wires(&mut self, wires: &Rc<[Wire]>) -> NodeId {
        let id = self.arena.create(Tag::Wires);
        self.set_wires(id, wires);
        id
    }

    fn create_hole(&mut self) -> NodeId {
        self.arena.create(Tag::Hole)
    }

    fn set_text(&mut self, node: NodeId, props: &TextProps, value: &str) {
        let node = self.arena.node_mut(node);
        node.text = Some(value.to_string());
        node.fg = props.fg.packed();
        node.bg = props.bg.packed();
        node.attrs = props.attrs.bits();
    }

    fn set_wires(&mut self, node: NodeId, wires: &Rc<[Wire]>) {
        self.arena.node_mut(node).wires = Rc::clone(wires);
    }

    fn set_div_props(&mut self, node: NodeId, props: &DivProps) {
        apply_div_props(self.arena.node_mut(node), props);
    }

    fn insert(&mut self, parent: NodeId, node: NodeId, before: Option<NodeId>) {
        self.arena.insert_before(parent, node, before);
    }

    fn remove(&mut self, node: NodeId) {
        self.arena.detach(node);
    }

    fn clear(&mut self, parent: NodeId) {
        self.arena.clear_children(parent);
    }

    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.arena.get(node).next
    }

    fn first_child(&self, parent: NodeId) -> Option<NodeId> {
        self.arena.get(parent).first_child
    }
}
