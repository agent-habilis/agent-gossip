//! Flexbox in two passes: measure (bottom-up, cached), then arrange (top-down).
//! Sizes are whole cells. Not here: `flex-basis` (use the width or the height),
//! `order`, `align-content`, the reverse directions, and percentages.

use crate::tui::arena::Arena;
use crate::tui::node_id::NodeId;
use crate::tui::tag::Tag;
use crate::tui::tui_node::TuiNode;
use crate::tui::width::{string_width, wrap_text};
use crate::tui::wrap::Wrap;
use crate::view::{AlignItems, Border, FlexDirection, FlexWrap, JustifyContent, Position, Side};

pub(crate) fn frame_of(node: &TuiNode) -> i32 {
    i32::from(node.border != Border::None)
}

pub(crate) fn is_text(tag: Tag) -> bool {
    matches!(tag, Tag::Text)
}

/// `value < 0` is "auto", otherwise cells.
pub(crate) fn resolve_dim(value: i32, _basis: i32) -> i32 {
    if value < 0 { -1 } else { value }
}

pub(crate) fn text_of(node: &TuiNode) -> String {
    node.text.clone().unwrap_or_default()
}

/// A place and a size, in cells.
#[derive(Clone, Copy)]
struct Area {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// One layout of a tree.
struct Pass<'arena> {
    arena: &'arena mut Arena,
    /// The key of the measure cache: see `LayoutState`.
    epoch: i64,
}

/// Lays the tree of `root` out on a screen of `(width, height)`.
pub(crate) fn arrange(arena: &mut Arena, epoch: i64, root: NodeId, (width, height): (i32, i32)) {
    arena.screen = (width, height);
    let screen = Area {
        x: 0,
        y: 0,
        width,
        height,
    };
    Pass { arena, epoch }.arrange(root, screen);
}

impl Pass<'_> {
    fn measure(&mut self, id: NodeId, (avail_w, avail_h): (i32, i32)) {
        let epoch = self.epoch;
        let node = self.arena.get(id);
        if node.m_epoch == epoch && node.m_avail_w == avail_w && node.m_avail_h == avail_h {
            return;
        }
        let node = self.arena.node_mut(id);
        node.m_epoch = epoch;
        node.m_avail_w = avail_w;
        node.m_avail_h = avail_h;
        let (tag, visible) = (node.tag, node.visible);
        if tag == Tag::Hole || !visible {
            node.mw = 0;
            node.mh = 0;
            return;
        }
        if is_text(tag) {
            measure_text(self.arena, id, avail_w, avail_h);
        } else {
            self.measure_box(id, (avail_w, avail_h));
        }
    }

    fn measure_box(&mut self, id: NodeId, (avail_w, avail_h): (i32, i32)) {
        let node = self.arena.get(id);
        let own_w = resolve_dim(node.width, avail_w);
        let own_h = resolve_dim(node.height, avail_h);
        let frame = 2 * frame_of(node);
        let pad_h = frame + i32::from(node.padding.left) + i32::from(node.padding.right);
        let pad_v = frame + i32::from(node.padding.top) + i32::from(node.padding.bottom);
        let row = node.flex_direction == FlexDirection::Row;
        let gap = i32::from(node.gap);
        let inner_w = ((if own_w >= 0 { own_w } else { avail_w }) - pad_h).max(0);
        let inner_h = ((if own_h >= 0 { own_h } else { avail_h }) - pad_v).max(0);

        let kids = flow_children(self.arena, id);
        let lines = self.split_lines(id, &kids, (inner_w, inner_h));
        let main = lines.iter().map(|line| line.main_size(gap)).max();
        let main = main.unwrap_or(0);
        let cross = lines.iter().map(|line| line.cross).sum::<i32>() + gaps_of(lines.len(), gap);

        let measured = self.arena.node_mut(id);
        let (content_w, content_h) = if row { (main, cross) } else { (cross, main) };
        measured.mw = if own_w >= 0 { own_w } else { content_w + pad_h };
        measured.mh = if own_h >= 0 { own_h } else { content_h + pad_v };
    }

    /// Measures the children, and starts a new line where the next one does not fit, if
    /// the node wraps.
    fn split_lines(
        &mut self,
        id: NodeId,
        kids: &[NodeId],
        (width, height): (i32, i32),
    ) -> Vec<Line> {
        let node = self.arena.get(id);
        let row = node.flex_direction == FlexDirection::Row;
        let wrap = node.flex_wrap == FlexWrap::Wrap;
        let gap = i32::from(node.gap);
        let available = if row { width } else { height };
        let mut lines: Vec<Line> = Vec::new();
        for &kid in kids {
            self.measure(kid, (width, height));
            let child = self.arena.get(kid);
            let (main, cross) = if row {
                (child.mw, child.mh)
            } else {
                (child.mh, child.mw)
            };
            let main = child.flex_basis.map_or(main, i32::from);
            match lines.last_mut() {
                Some(line) if !wrap || line.main_size(gap) + gap + main <= available => {
                    line.push(kid, main, cross);
                }
                _ => lines.push(Line::new(kid, main, cross)),
            }
        }
        lines
    }

    fn arrange(&mut self, id: NodeId, area: Area) {
        let node = self.arena.node_mut(id);
        node.lx = area.x;
        node.ly = area.y;
        node.lw = area.width;
        node.lh = area.height;
        if node.tag == Tag::Hole || !node.visible {
            return;
        }
        if is_text(node.tag) {
            self.wrap_to(id, area.width);
            return;
        }
        let frame = frame_of(node);
        let pad = node.padding;
        let content = Area {
            x: area.x + frame + i32::from(pad.left),
            y: area.y + frame + i32::from(pad.top),
            width: (area.width - 2 * frame - i32::from(pad.left) - i32::from(pad.right)).max(0),
            height: (area.height - 2 * frame - i32::from(pad.top) - i32::from(pad.bottom)).max(0),
        };
        self.arrange_children(id, content);
    }

    /// Wraps the text of a node again, for the width that it got.
    fn wrap_to(&mut self, id: NodeId, width: i32) {
        let node = self.arena.get(id);
        if node.wrap == Wrap::None && node.lines.is_some() {
            return;
        }
        let columns = usize::try_from(width.max(0)).unwrap_or(0);
        let lines: Vec<String> = wrap_text(&text_of(node), columns, node.wrap).collect();
        self.arena.node_mut(id).lines = Some(lines);
    }

    /// A child with a position of its own, wires, or a child that is not shown.
    fn arrange_out_of_flow(&mut self, child: NodeId, content: Area) {
        let node = self.arena.get(child);
        let (tag, position, visible) = (node.tag, node.position, node.visible);
        let (screen_width, screen_height) = self.arena.screen;
        match position {
            Position::At(x, y) if visible => {
                self.measure(child, (content.width, content.height));
                let node = self.arena.get(child);
                let area = Area {
                    x: content.x + x,
                    y: content.y + y,
                    width: node.mw,
                    height: node.mh,
                };
                self.arrange(child, area);
            }
            Position::Fixed(side) if visible => {
                self.measure(child, (screen_width, screen_height));
                let height = self.arena.get(child).mh;
                let y = match side {
                    Side::Top => 0,
                    Side::Bottom => screen_height - height,
                };
                let area = Area {
                    x: 0,
                    y,
                    width: screen_width,
                    height,
                };
                self.arrange(child, area);
            }
            Position::At(..) | Position::Fixed(_) | Position::Flow => {
                let node = self.arena.node_mut(child);
                (node.lx, node.ly) = (content.x, content.y);
                (node.lw, node.lh) = if tag == Tag::Wires {
                    (content.width, content.height)
                } else {
                    (0, 0)
                };
            }
        }
    }

    fn arrange_children(&mut self, node_id: NodeId, content: Area) {
        let (scroll_x, scroll_y) = self.arena.get(node_id).scroll;
        let content = Area {
            x: content.x - scroll_x,
            y: content.y - scroll_y,
            ..content
        };
        let all_children: Vec<NodeId> = self.arena.children(node_id).collect();
        for child in all_children {
            if !self.arena.get(child).in_flow() {
                self.arrange_out_of_flow(child, content);
            }
        }

        let kids = flow_children(self.arena, node_id);
        let mut lines = self.split_lines(node_id, &kids, (content.width, content.height));
        let node = self.arena.get(node_id);
        let row = node.flex_direction == FlexDirection::Row;
        let whole_cross = if row { content.height } else { content.width };
        if node.flex_wrap == FlexWrap::NoWrap {
            for line in &mut lines {
                line.cross = whole_cross;
            }
        }
        let gap = i32::from(node.gap);
        let mut area = content;
        for line in lines {
            let cross = line.cross;
            if row {
                area.height = cross;
                self.arrange_line(node_id, line, area);
                area.y += cross + gap;
            } else {
                area.width = cross;
                self.arrange_line(node_id, line, area);
                area.x += cross + gap;
            }
        }
    }

    /// Puts the children of one line in `area`.
    fn arrange_line(&mut self, node_id: NodeId, mut line: Line, area: Area) {
        let Area {
            x,
            y,
            width,
            height,
        } = area;
        let node = self.arena.get(node_id);
        let row = node.flex_direction == FlexDirection::Row;
        let (gap, justify, align_items) =
            (i32::from(node.gap), node.justify_content, node.align_items);
        let available = if row { width } else { height };
        let missing_or_free = available - line.main_size(gap);
        flex(self.arena, &mut line, missing_or_free);
        let free = (available - line.main_size(gap)).max(0);

        let mut used = 0;
        let count = line.kids.len();
        for (index, (&kid, &main)) in line.kids.iter().zip(&line.main).enumerate() {
            let offset = used + space_before(justify, free, index, count);
            used += main + gap;

            // The size that it got can make its text wrap in another way.
            let (kid_w, kid_h) = if row { (main, height) } else { (width, main) };
            self.measure(kid, (kid_w, kid_h));
            let child = self.arena.get(kid);
            let align = child.align_self.unwrap_or(align_items);
            let (own, measured, cross) = if row {
                (resolve_dim(child.height, height), child.mh, height)
            } else {
                (resolve_dim(child.width, width), child.mw, width)
            };
            let size = if own >= 0 {
                own
            } else if align == AlignItems::Stretch {
                cross
            } else {
                measured
            };
            let shift = match align {
                AlignItems::FlexStart | AlignItems::Stretch => 0,
                AlignItems::Center => (cross - size).max(0) / 2,
                AlignItems::FlexEnd => (cross - size).max(0),
            };
            let place = if row {
                Area {
                    x: x + offset,
                    y: y + shift,
                    width: main,
                    height: size,
                }
            } else {
                Area {
                    x: x + shift,
                    y: y + offset,
                    width: size,
                    height: main,
                }
            };
            self.arrange(kid, place);
        }
    }
}

fn measure_text(arena: &mut Arena, id: NodeId, avail_w: i32, avail_h: i32) {
    let (own_w, own_h, wrap, text) = {
        let node = arena.get(id);
        (
            resolve_dim(node.width, avail_w),
            resolve_dim(node.height, avail_h),
            node.wrap,
            text_of(node),
        )
    };
    let wrap_width = if own_w >= 0 { own_w } else { avail_w };
    let lines: Vec<String> =
        wrap_text(&text, usize::try_from(wrap_width.max(0)).unwrap_or(0), wrap).collect();
    let widths = lines
        .iter()
        .map(|line| i32::try_from(string_width(line)).unwrap_or(i32::MAX));
    let widest = widths.max().unwrap_or(0);
    let node = arena.node_mut(id);
    let line_count = i32::try_from(lines.len()).unwrap_or(i32::MAX);
    node.lines = Some(lines);
    node.mw = if own_w >= 0 {
        own_w
    } else {
        widest.min(avail_w)
    };
    node.mh = if own_h >= 0 { own_h } else { line_count };
}

/// Children that go together on the main axis.
struct Line {
    kids: Vec<NodeId>,
    /// The size of each child on the main axis.
    main: Vec<i32>,
    /// The size of the largest child on the cross axis.
    cross: i32,
}

impl Line {
    fn new(kid: NodeId, main: i32, cross: i32) -> Self {
        Self {
            kids: vec![kid],
            main: vec![main],
            cross,
        }
    }

    fn push(&mut self, kid: NodeId, main: i32, cross: i32) {
        self.kids.push(kid);
        self.main.push(main);
        self.cross = self.cross.max(cross);
    }

    fn main_size(&self, gap: i32) -> i32 {
        self.main.iter().sum::<i32>() + gaps_of(self.kids.len(), gap)
    }
}

/// The cells of the gaps between this many things.
fn gaps_of(count: usize, gap: i32) -> i32 {
    gap * (i32::try_from(count).unwrap_or(i32::MAX) - 1).max(0)
}

fn flow_children(arena: &Arena, id: NodeId) -> Vec<NodeId> {
    let children = arena.children(id);
    children
        .filter(|child| arena.get(*child).in_flow())
        .collect()
}

/// The part of the `free` cells that goes before the child at `index`.
fn space_before(justify: JustifyContent, free: i32, index: usize, count: usize) -> i32 {
    // In `i64`, as `free * index` can be more than an `i32` holds.
    let index = i64::try_from(index).unwrap_or(0);
    let count = i64::try_from(count).unwrap_or(1);
    let cells = i64::from(free);
    // From the start each time, so that rounding does not add up.
    let space = match justify {
        JustifyContent::FlexStart => 0,
        JustifyContent::Center => cells / 2,
        JustifyContent::FlexEnd => cells,
        JustifyContent::SpaceBetween => cells * index / (count - 1).max(1),
        JustifyContent::SpaceAround => cells * (2 * index + 1) / (2 * count),
        JustifyContent::SpaceEvenly => cells * (index + 1) / (count + 1),
    };
    i32::try_from(space).unwrap_or(free)
}

/// The sizes that `free` cells make for children of no size of their own, by the rule of the
/// layout: what a `flex_basis` of 0 gets for each `flex_grow`.
#[must_use]
pub fn shares<const COUNT: usize>(free: i32, factors: [u16; COUNT]) -> [i32; COUNT] {
    let mut sizes = [0; COUNT];
    share(&mut sizes, &factors, free);
    sizes
}

/// Gives the `free` cells of the line to its children, or takes the missing ones
/// (`free < 0`) from them.
fn flex(arena: &Arena, line: &mut Line, free: i32) {
    let factors = line.kids.iter().map(|kid| {
        let node = arena.get(*kid);
        if free > 0 {
            node.flex_grow
        } else {
            node.flex_shrink
        }
    });
    let factors: Vec<u16> = factors.collect();
    share(&mut line.main, &factors, free);
}

/// Adds `free` to the sizes in proportion to the factors, or takes it from them if it is
/// negative, and then also in proportion to the sizes. No size goes below 0: what such
/// a child cannot give, the others give in the next round. What is left after the division
/// goes one cell at a time to the first children, so that the same input always gives
/// the same sizes.
fn share(sizes: &mut [i32], factors: &[u16], free: i32) {
    let weight = |size: i32, factor: u16| {
        if free > 0 {
            i64::from(factor)
        } else {
            i64::from(factor) * i64::from(size)
        }
    };
    let mut left = free;
    while left != 0 {
        let pairs = sizes.iter().zip(factors);
        let total: i64 = pairs.map(|(size, factor)| weight(*size, *factor)).sum();
        if total == 0 {
            return;
        }
        let round = left;
        for (size, factor) in sizes.iter_mut().zip(factors) {
            let part = i64::from(round) * weight(*size, *factor) / total;
            let part = i32::try_from(part).unwrap_or(0).max(-*size);
            *size += part;
            left -= part;
        }
        for (size, factor) in sizes.iter_mut().zip(factors) {
            if left != 0 && weight(*size, *factor) > 0 {
                *size += left.signum();
                left -= left.signum();
            }
        }
    }
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use crate::tui::arena::Arena;
    use crate::tui::layout_state::LayoutState;
    use crate::tui::tag::Tag;
    use crate::tui::tui_node::TuiNode;
    use crate::view;
    use crate::view::{AlignItems, Border, FlexDirection, FlexWrap, JustifyContent};
    #[test]
    fn a_row_of_two_fixed_children_places_them_side_by_side() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        arena.node_mut(root).flex_direction = FlexDirection::Row;
        let first = arena.create(Tag::Div);
        arena.node_mut(first).width = 5;
        arena.node_mut(first).height = 3;
        let second = arena.create(Tag::Div);
        arena.node_mut(second).width = 7;
        arena.node_mut(second).height = 3;
        arena.append(root, first);
        arena.append(root, second);

        LayoutState::new().layout(&mut arena, root, (20, 10));

        assert_eq!(
            (arena.get(first).lx, arena.get(first).lw),
            (0, 5),
            "the first fixed child is placed at the left edge with its width"
        );
        assert_eq!(
            (arena.get(second).lx, arena.get(second).lw),
            (5, 7),
            "the second fixed child is placed after the first"
        );
    }

    #[test]
    fn one_flexed_child_absorbs_the_leftover_space() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        arena.node_mut(root).flex_direction = FlexDirection::Row;
        let fixed = arena.create(Tag::Div);
        arena.node_mut(fixed).width = 10;
        let flexed = arena.create(Tag::Div);
        arena.node_mut(flexed).flex_grow = 1;
        arena.append(root, fixed);
        arena.append(root, flexed);

        LayoutState::new().layout(&mut arena, root, (30, 5));

        assert_eq!(arena.get(fixed).lw, 10, "the fixed child keeps its width");
        assert_eq!(
            arena.get(flexed).lw,
            20,
            "the flexed child absorbs the leftover width"
        );
    }

    #[test]
    fn justify_end_pushes_children_to_the_far_edge() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        {
            let node = arena.node_mut(root);
            node.flex_direction = FlexDirection::Row;
            node.justify_content = JustifyContent::FlexEnd;
        }
        let first = arena.create(Tag::Div);
        arena.node_mut(first).width = 4;
        arena.append(root, first);

        LayoutState::new().layout(&mut arena, root, (10, 3));

        assert_eq!(
            arena.get(first).lx,
            6,
            "justify end pushes the child to the far edge"
        );
    }

    #[test]
    fn padding_and_border_shrink_the_content_box() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        {
            let node = arena.node_mut(root);
            node.border = Border::Single;
            node.padding = view::Padding::all(1);
        }
        let child = arena.create(Tag::Div);
        arena.node_mut(child).flex_grow = 1;
        arena.append(root, child);

        LayoutState::new().layout(&mut arena, root, (10, 10));

        // 1 cell of border + 1 cell of padding on each side.
        assert_eq!(
            (arena.get(child).lx, arena.get(child).ly),
            (2, 2),
            "padding and border place the child inside the box"
        );
        assert_eq!(
            (arena.get(child).lw, arena.get(child).lh),
            (6, 6),
            "padding and border shrink the child's box"
        );
    }

    #[test]
    fn a_hole_child_is_skipped_and_occupies_nothing() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        arena.node_mut(root).flex_direction = FlexDirection::Row;
        let hole = arena.create(Tag::Hole);
        let first = arena.create(Tag::Div);
        arena.node_mut(first).width = 5;
        arena.append(root, hole);
        arena.append(root, first);

        LayoutState::new().layout(&mut arena, root, (20, 5));

        assert_eq!(
            arena.get(first).lx,
            0,
            "a hole child is skipped at the start"
        ); // the hole claimed no space before it
        assert_eq!(
            (arena.get(hole).lw, arena.get(hole).lh),
            (0, 0),
            "a hole child occupies no space"
        );
    }

    /// The columns `(x, width)` and rows `(y, height)` of the children.
    type Places = Vec<((i32, i32), (i32, i32))>;

    /// A row in 20 x 6 cells with a child of each `(width, height)`.
    fn row(
        sizes: &[(i32, i32)],
        parent: impl FnOnce(&mut TuiNode),
        child: impl Fn(usize, &mut TuiNode),
    ) -> Places {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        arena.node_mut(root).flex_direction = FlexDirection::Row;
        parent(arena.node_mut(root));
        for (index, (width, height)) in sizes.iter().enumerate() {
            let id = arena.create(Tag::Div);
            let node = arena.node_mut(id);
            (node.width, node.height) = (*width, *height);
            child(index, node);
            arena.append(root, id);
        }
        LayoutState::new().layout(&mut arena, root, (20, 6));
        let nodes = arena.children(root).map(|id| arena.get(id));
        nodes
            .map(|node| ((node.lx, node.lw), (node.ly, node.lh)))
            .collect()
    }

    fn columns(places: Places) -> Vec<(i32, i32)> {
        places.into_iter().map(|(column, _)| column).collect()
    }

    #[test]
    fn justify_content_puts_the_free_space() {
        let cases = [
            (JustifyContent::FlexStart, [0, 2, 4]),
            (JustifyContent::Center, [7, 9, 11]),
            (JustifyContent::FlexEnd, [14, 16, 18]),
            (JustifyContent::SpaceBetween, [0, 9, 18]),
            (JustifyContent::SpaceAround, [2, 9, 15]),
            (JustifyContent::SpaceEvenly, [3, 9, 14]),
        ];
        for (justify, expected) in cases {
            let places = row(
                &[(2, 1); 3],
                |node| node.justify_content = justify,
                |_, _| {},
            );
            let starts: Vec<i32> = columns(places).iter().map(|column| column.0).collect();
            assert_eq!(starts, expected, "{justify:?}");
        }
    }

    #[test]
    fn flex_grow_shares_the_free_space() {
        let places = row(
            &[(2, 1); 3],
            |_| {},
            |index, node| node.flex_grow = [1, 0, 3][index],
        );
        // 14 free cells: 3.5 and 10.5. The cell that is left goes to the first.
        assert_eq!(
            columns(places),
            [(0, 6), (6, 2), (8, 12)],
            "fixed columns keep their width and the flexible one takes the rest"
        );
    }

    #[test]
    fn a_basis_of_0_shares_the_row_whatever_the_content() {
        // 20 cells and a gap are 19 for children of 2 and 15: the one that is left goes to the
        // first.
        let places = row(
            &[(2, 1), (15, 1)],
            |node| node.gap = 1,
            |_, node| (node.flex_grow, node.flex_basis) = (1, Some(0)),
        );
        assert_eq!(
            columns(places),
            [(0, 10), (11, 9)],
            "the content has no part"
        );
        assert_eq!(
            super::shares(19, [1, 1]),
            [10, 9],
            "as the layout shares it"
        );
    }

    #[test]
    fn flex_shrink_takes_the_missing_space_in_proportion_to_the_size() {
        let places = row(
            &[(20, 1), (10, 1), (5, 1)],
            |_| {},
            |index, node| node.flex_shrink = [1, 1, 0][index],
        );
        assert_eq!(
            columns(places),
            [(0, 10), (10, 5), (15, 5)],
            "only children that may shrink give up columns"
        );
        let full = row(&[(15, 1), (15, 1)], |_| {}, |_, _| {});
        assert_eq!(
            columns(full),
            [(0, 15), (15, 15)],
            "the default is no shrink"
        );
    }

    #[test]
    fn align_self_goes_before_align_items() {
        let places = row(
            &[(2, 2), (2, 2), (2, -1)],
            |node| node.align_items = AlignItems::Center,
            |index, node| {
                node.align_self =
                    [None, Some(AlignItems::FlexEnd), Some(AlignItems::Stretch)][index];
            },
        );
        let rows: Vec<(i32, i32)> = places.into_iter().map(|(_, row)| row).collect();
        assert_eq!(
            rows,
            [(2, 2), (4, 2), (0, 6)],
            "wrapping starts a new line below the tallest one"
        );
    }

    #[test]
    fn flex_wrap_continues_on_a_line_below_the_highest_child() {
        let places = row(
            &[(8, 1), (8, 2), (8, 1)],
            |node| {
                node.flex_wrap = FlexWrap::Wrap;
                node.gap = 1;
            },
            |index, node| node.flex_grow = u16::from(index == 2),
        );
        let expected = [((0, 8), (0, 1)), ((9, 8), (0, 2)), ((0, 20), (3, 1))];
        assert_eq!(
            places, expected,
            "alignment moves each child inside its line"
        );
    }

    #[test]
    fn a_div_that_wraps_is_as_high_as_its_lines() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        let wrapping = arena.create(Tag::Div);
        {
            let node = arena.node_mut(wrapping);
            node.flex_direction = FlexDirection::Row;
            node.flex_wrap = FlexWrap::Wrap;
            node.gap = 1;
        }
        arena.append(root, wrapping);
        for _ in 0..3 {
            let item = arena.create(Tag::Div);
            (arena.node_mut(item).width, arena.node_mut(item).height) = (8, 2);
            arena.append(wrapping, item);
        }
        let below = arena.create(Tag::Div);
        arena.node_mut(below).height = 1;
        arena.append(root, below);
        LayoutState::new().layout(&mut arena, root, (20, 10));
        assert_eq!(
            arena.get(wrapping).lh,
            5,
            "the text wraps to the width that it got"
        );
        assert_eq!(
            arena.get(below).ly,
            5,
            "the next child starts after all wrapped lines"
        );
    }

    #[test]
    fn a_child_that_cannot_shrink_more_leaves_the_rest_to_the_others() {
        let mut sizes = [10, 100];
        super::share(&mut sizes, &[10, 1], -50);
        assert_eq!(sizes, [0, 60], "a hole takes nothing from its sibling");
    }
}
