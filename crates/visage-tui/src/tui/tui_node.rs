use std::rc::Rc;

use crate::tui::color::DEFAULT_COLOR;
use crate::tui::node_id::NodeId;
use crate::tui::tag::Tag;
use crate::tui::text_align::TextAlign;
use crate::tui::truncate::Truncate;
use crate::tui::wrap::Wrap;
use crate::view::{
    AlignItems, Border, FlexDirection, FlexWrap, JustifyContent, Padding, Position, Wire,
};

#[derive(Debug, Clone)]
pub struct TuiNode {
    pub tag: Tag,

    // Tree — doubly-linked list of children, arena-indexed.
    pub parent: Option<NodeId>,
    pub previous: Option<NodeId>,
    pub next: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub child_count: u32,

    // Box model.
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    /// Absolute cells, or -1 for "auto".
    pub width: i32,
    pub height: i32,
    pub flex_grow: u16,
    pub flex_shrink: u16,
    pub flex_basis: Option<u16>,
    pub align_self: Option<AlignItems>,
    pub padding: Padding,
    pub gap: u16,
    pub justify_content: JustifyContent,
    pub align_items: AlignItems,
    pub border: Border,
    pub border_fg: i32,
    pub title: Option<String>,
    pub visible: bool,
    pub position: Position,
    pub scroll: (i32, i32),
    pub wires: Rc<[Wire]>,

    // Style.
    pub fg: i32,
    pub bg: i32,
    pub attrs: u8,

    // Text.
    /// A `text` node's own text prop, or a `#text` leaf's data.
    pub text: Option<String>,
    pub wrap: Wrap,
    pub truncate: Truncate,
    pub text_align: TextAlign,

    // Written by the layout pass — absolute cell coordinates of the
    // BORDER box.
    pub lx: i32,
    pub ly: i32,
    pub lw: i32,
    pub lh: i32,
    pub lines: Option<Vec<String>>,

    // Measure cache.
    pub mw: i32,
    pub mh: i32,
    pub m_epoch: i64,
    pub m_avail_w: i32,
    pub m_avail_h: i32,
}

impl TuiNode {
    /// Takes part in the row or column of its parent.
    pub(crate) fn in_flow(&self) -> bool {
        self.visible
            && self.position == Position::Flow
            && !matches!(self.tag, Tag::Hole | Tag::Wires)
    }

    pub(crate) fn new(tag: Tag) -> Self {
        Self {
            tag,
            parent: None,
            previous: None,
            next: None,
            first_child: None,
            last_child: None,
            child_count: 0,
            flex_direction: FlexDirection::Column,
            flex_wrap: FlexWrap::NoWrap,
            width: -1,
            height: -1,
            flex_grow: 0,
            flex_shrink: 0,
            flex_basis: None,
            align_self: None,
            padding: Padding::default(),
            gap: 0,
            justify_content: JustifyContent::FlexStart,
            align_items: AlignItems::Stretch,
            border: Border::None,
            border_fg: DEFAULT_COLOR,
            title: None,
            visible: true,
            position: Position::Flow,
            scroll: (0, 0),
            wires: Rc::from([]),
            fg: DEFAULT_COLOR,
            bg: DEFAULT_COLOR,
            attrs: 0,
            text: None,
            wrap: Wrap::None,
            truncate: Truncate::End,
            text_align: TextAlign::Left,
            lx: 0,
            ly: 0,
            lw: 0,
            lh: 0,
            lines: None,
            mw: 0,
            mh: 0,
            m_epoch: -1,
            m_avail_w: -1,
            m_avail_h: -1,
        }
    }
}
