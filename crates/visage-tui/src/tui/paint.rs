//! The paint walk that fills a [`ScreenBuffer`]. It always repaints the whole
//! buffer: [`super::diff`] is what keeps the output small. Every box clips its
//! children to its content box.

use std::collections::HashMap;
use std::iter::Enumerate;
use std::slice::Iter;

use crate::style::Color;
use crate::tui::arena::Arena;
use crate::tui::clip::Clip;
use crate::tui::color::{DEFAULT_COLOR, DIM};
use crate::tui::node_id::NodeId;
use crate::tui::screen_buffer::ScreenBuffer;
use crate::tui::style::Style;
use crate::tui::tag::Tag;
use crate::tui::text_align::TextAlign;
use crate::tui::truncate::Truncate;
use crate::tui::tui_node::TuiNode;
use crate::tui::width::{char_width, graphemes, string_width, truncate as truncate_text};
use crate::view::{Animation, Border, Position, Wire};

/// Order is top-left, top-right, bottom-left, bottom-right, horizontal,
/// vertical.
pub(crate) const BORDER_SINGLE: [char; 6] = ['┌', '┐', '└', '┘', '─', '│'];

pub(crate) const BORDER_ROUND: [char; 6] = ['╭', '╮', '╰', '╯', '─', '│'];

pub(crate) const BORDER_DOUBLE: [char; 6] = ['╔', '╗', '╚', '╝', '═', '║'];

pub(crate) const BORDER_BOLD: [char; 6] = ['┏', '┓', '┗', '┛', '━', '┃'];

pub(crate) const BORDER_ASCII: [char; 6] = ['+', '+', '+', '+', '-', '|'];

pub(crate) fn border_chars(style: Border) -> Option<[char; 6]> {
    match style {
        Border::None => None,
        Border::Single => Some(BORDER_SINGLE),
        Border::Round => Some(BORDER_ROUND),
        Border::Double => Some(BORDER_DOUBLE),
        Border::Bold => Some(BORDER_BOLD),
        Border::Ascii => Some(BORDER_ASCII),
    }
}

pub(crate) const ROOT_STYLE: Style = Style {
    fg: DEFAULT_COLOR,
    bg: DEFAULT_COLOR,
    attrs: 0,
};

pub fn paint(buffer: &mut ScreenBuffer, arena: &Arena, root: NodeId) {
    buffer.clear();
    let clip = Clip {
        x: 0,
        y: 0,
        right: buffer.width,
        bottom: buffer.height,
    };
    let mut painter = Painter {
        buffer,
        arena,
        fixed: Vec::new(),
    };
    painter.node(root, clip, ROOT_STYLE);
    // Over all the rest, and not clipped by a parent. A fixed node can hold another.
    let mut next = 0;
    while let Some(&(node, style)) = painter.fixed.get(next) {
        next += 1;
        let area = area_of(arena.get(node));
        Canvas {
            buffer: painter.buffer,
            clip,
        }
        .fill(area, style);
        painter.node(node, clip, style);
    }
}

/// The border box of a node.
fn area_of(node: &TuiNode) -> Clip {
    Clip {
        x: node.lx,
        y: node.ly,
        right: node.lx + node.lw,
        bottom: node.ly + node.lh,
    }
}

/// The walk over the tree.
struct Painter<'frame> {
    buffer: &'frame mut ScreenBuffer,
    arena: &'frame Arena,
    /// The fixed nodes that the walk met, each with the style that it inherits.
    fixed: Vec<(NodeId, Style)>,
}

impl Painter<'_> {
    fn node(&mut self, id: NodeId, clip: Clip, inherited: Style) {
        let arena = self.arena;
        let node = arena.get(id);
        if !node.visible || node.tag == Tag::Hole {
            return;
        }
        if node.lw <= 0 || node.lh <= 0 {
            return;
        }

        // Inheritance: fg/bg inherit exactly when the node's own value is
        // DEFAULT_COLOR — there is deliberately no way to reset back to the
        // terminal default under an ancestor that set a color. `attrs` is a
        // bitwise OR up the tree, so there is no way to un-set a parent's bit.
        let style = Style {
            fg: if node.fg == DEFAULT_COLOR {
                inherited.fg
            } else {
                node.fg
            },
            bg: if node.bg == DEFAULT_COLOR {
                inherited.bg
            } else {
                node.bg
            },
            attrs: inherited.attrs | node.attrs,
        };

        let mut canvas = Canvas {
            buffer: self.buffer,
            clip,
        };
        // The background covers the node's whole border box, text included —
        // a stretched `text` node is a full-width highlighted row.
        if style.bg != DEFAULT_COLOR {
            canvas.fill(area_of(node), style);
        }

        if node.tag == Tag::Wires {
            paint_wires(&mut canvas, node, style);
            return;
        }
        if node.tag == Tag::Text {
            paint_text(&mut canvas, node, style);
            return;
        }
        if node.border != Border::None {
            paint_border(&mut canvas, node, style);
        }

        let frame = i32::from(node.border != Border::None);
        let child_clip = clip.intersect(Clip {
            x: node.lx + frame + i32::from(node.padding.left),
            y: node.ly + frame + i32::from(node.padding.top),
            right: node.lx + node.lw - frame - i32::from(node.padding.right),
            bottom: node.ly + node.lh - frame - i32::from(node.padding.bottom),
        });
        for child in arena.children(id) {
            if matches!(arena.get(child).position, Position::Fixed(_)) {
                self.fixed.push((child, style));
            } else {
                self.node(child, child_clip, style);
            }
        }
    }
}

const UP: usize = 1;
const DOWN: usize = 2;
const LEFT: usize = 4;
const RIGHT: usize = 8;

/// The line of a cell, by the sides that it connects: `UP | DOWN | LEFT | RIGHT`.
const WIRE_CHARS: [&str; 16] = [
    " ", "│", "│", "│", "─", "┘", "┐", "┤", "─", "└", "┌", "├", "─", "┴", "┬", "┼",
];

/// The line of a cell of a wire with round corners.
fn rounded_char(sides: usize) -> &'static str {
    match WIRE_CHARS[sides] {
        "┌" => "╭",
        "┐" => "╮",
        "└" => "╰",
        "┘" => "╯",
        other => other,
    }
}

/// How a wire shows a cell at one step of the clock. Where wires share a cell, the
/// later one of these goes over the earlier one.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Flow {
    /// A part that does not move, of a line that is dim.
    Dim,
    /// A part that does not move, of a line that is not.
    Still,
    Lit,
    Dot,
}

/// The columns that are as long as one row: a cell of a monospaced font is about
/// twice as high as it is wide.
const COLUMNS_PER_ROW: i32 = 2;

impl Flow {
    /// `distance` is in columns from the start of the wire to the far side of the
    /// cell, and `length` is the columns that the wire covers in the cell. One step
    /// of the clock moves the pattern one column away from the start, so it has the
    /// same speed on the screen in both directions.
    /// The parts that do not move are `rest`.
    fn at(animation: Animation, (distance, length): (i32, i32), clock: i32, rest: Self) -> Self {
        let phase = |period: i32| (distance - clock).rem_euclid(period);
        match animation {
            Animation::Dots if phase(16) < length => Self::Dot,
            Animation::Dashes if phase(6) < 2 => Self::Lit,
            Animation::Pulse if phase(24) < 6 => Self::Lit,
            Animation::Dots | Animation::Dashes | Animation::Pulse => rest,
        }
    }
}

struct WireCell {
    /// The sides that the cell connects: `UP | DOWN | LEFT | RIGHT`.
    sides: usize,
    fg: i32,
    flow: Flow,
    /// All wires in the cell have round corners.
    rounded: bool,
}

/// Collects the sides of each visible cell first, and draws after, so wires that
/// share a cell join in it.
fn paint_wires(canvas: &mut Canvas<'_>, node: &TuiNode, style: Style) {
    let mut cells: HashMap<(i32, i32), WireCell> = HashMap::new();
    for wire in node.wires.iter() {
        let rest = if wire.dim.unwrap_or(wire.animation.is_some()) {
            Flow::Dim
        } else {
            Flow::Still
        };
        let mut distance = 0;
        for pair in wire.points.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            debug_assert!(
                start.0 == end.0 || start.1 == end.1,
                "a wire has only straight lines"
            );
            let segment = Segment {
                wire,
                rest,
                ends: (start, end),
                distance,
            };
            add_segment(canvas, &mut cells, node, &segment);
            distance += (end.0 - start.0).abs() + (end.1 - start.1).abs() * COLUMNS_PER_ROW;
        }
    }
    let color_of = |fg: i32| if fg == DEFAULT_COLOR { style.fg } else { fg };
    for ((x, y), cell) in cells {
        let glyph = if cell.flow == Flow::Dot {
            "•"
        } else if cell.rounded {
            rounded_char(cell.sides)
        } else {
            WIRE_CHARS[cell.sides]
        };
        let dim = if cell.flow == Flow::Dim { DIM } else { 0 };
        let look = Style {
            fg: color_of(cell.fg),
            attrs: style.attrs | dim,
            ..style
        };
        canvas.put((x, y), (glyph, 1), look);
    }
    // After all lines, so that no other wire covers an endpoint.
    for wire in node.wires.iter() {
        let ends = [
            (wire.points.first(), wire.start),
            (wire.points.last(), wire.end),
        ];
        for (point, glyph) in ends {
            let (Some((x, y)), Some(glyph)) = (point, glyph) else {
                continue;
            };
            let mut bytes = [0; 4];
            let glyph = glyph.encode_utf8(&mut bytes);
            if char_width(glyph) == 1 {
                let look = Style {
                    fg: color_of(wire.color.packed()),
                    ..style
                };
                canvas.put((node.lx + x, node.ly + y), (glyph, 1), look);
            }
        }
    }
}

/// One straight line of a wire.
struct Segment<'wire> {
    wire: &'wire Wire,
    /// How the parts that do not move look.
    rest: Flow,
    ends: ((i32, i32), (i32, i32)),
    /// The columns of the wire before this line.
    distance: i32,
}

/// Adds the cells of `segment` that the clip shows.
fn add_segment(
    canvas: &mut Canvas<'_>,
    cells: &mut HashMap<(i32, i32), WireCell>,
    node: &TuiNode,
    segment: &Segment<'_>,
) {
    let Segment {
        wire,
        rest,
        ends: (start, end),
        distance,
    } = *segment;
    let clip = canvas.clip;
    let (low, high) = (start.min(end), start.max(end));
    let (x0, y0) = (node.lx + low.0, node.ly + low.1);
    let (x1, y1) = (node.lx + high.0, node.ly + high.1);
    for y in y0.max(clip.y)..=y1.min(clip.bottom - 1) {
        for x in x0.max(clip.x)..=x1.min(clip.right - 1) {
            let sides = sides_of((x, y), (x0, y0), (x1, y1));
            let rows = (y - node.ly - start.1).abs();
            let from_start = (x - node.lx - start.0).abs() + rows * COLUMNS_PER_ROW;
            // The first cell is also the last one of the line before it.
            let length = if rows == 0 { 1 } else { COLUMNS_PER_ROW };
            let flow = wire.animation.map_or(rest, |animation| {
                canvas.buffer.animated = true;
                let span = (distance + from_start, length);
                Flow::at(animation, span, canvas.buffer.clock, rest)
            });
            add_wire_cell(cells, ((x, y), sides), wire, flow);
        }
    }
}

/// The sides that a cell of the straight line from `low` to `high` connects.
fn sides_of((x, y): (i32, i32), low: (i32, i32), high: (i32, i32)) -> usize {
    let up = if y > low.1 { UP } else { 0 };
    let down = if y < high.1 { DOWN } else { 0 };
    let left = if x > low.0 { LEFT } else { 0 };
    let right = if x < high.0 { RIGHT } else { 0 };
    up | down | left | right
}

fn add_wire_cell(
    cells: &mut HashMap<(i32, i32), WireCell>,
    (at, sides): ((i32, i32), usize),
    wire: &Wire,
    flow: Flow,
) {
    let moves = matches!(flow, Flow::Lit | Flow::Dot);
    let fg = if moves && wire.animation_color != Color::Inherit {
        wire.animation_color.packed()
    } else {
        wire.color.packed()
    };
    let cell = cells.entry(at).or_insert(WireCell {
        sides,
        fg,
        flow,
        rounded: true,
    });
    cell.rounded &= wire.rounded;
    cell.sides |= sides;
    if flow >= cell.flow {
        cell.fg = fg;
        cell.flow = flow;
    }
}

fn paint_text(canvas: &mut Canvas<'_>, node: &TuiNode, style: Style) {
    let empty = Vec::new();
    let lines = node.lines.as_ref().unwrap_or(&empty);
    let indexed_lines: Enumerate<Iter<'_, String>> = lines.iter().enumerate();
    for (i, raw_line) in indexed_lines {
        let Ok(row) = i32::try_from(i) else { break };
        if row >= node.lh {
            break; // lines beyond node.lh are dropped, never clipped
        }
        let width = i32::try_from(string_width(raw_line)).unwrap_or(i32::MAX);
        let line = if width > node.lw && node.truncate != Truncate::None {
            truncate_text(
                raw_line,
                usize::try_from(node.lw.max(0)).unwrap_or(0),
                node.truncate,
            )
        } else {
            raw_line.clone()
        };
        canvas.write((aligned_x(node, &line), node.ly + row), &line, style);
    }
}

/// The column that a line of text starts in.
fn aligned_x(node: &TuiNode, line: &str) -> i32 {
    let slack = node.lw - i32::try_from(string_width(line)).unwrap_or(0);
    let slack = slack.max(0);
    node.lx
        + match node.text_align {
            TextAlign::Left => 0,
            TextAlign::Center => slack / 2,
            TextAlign::Right => slack,
        }
}

fn paint_border(canvas: &mut Canvas<'_>, node: &TuiNode, style: Style) {
    let Some(chars) = border_chars(node.border) else {
        return;
    };
    let edge = if node.border_fg == DEFAULT_COLOR {
        style
    } else {
        Style {
            fg: node.border_fg,
            ..style
        }
    };
    let left = node.lx;
    let top = node.ly;
    let right = node.lx + node.lw - 1;
    let bottom = node.ly + node.lh - 1;

    let mut draw = |x, y, line: char| {
        canvas.put((x, y), (line.encode_utf8(&mut [0; 4]), 1), edge);
    };
    for x in (left + 1)..right {
        draw(x, top, chars[4]);
        draw(x, bottom, chars[4]);
    }
    for y in (top + 1)..bottom {
        draw(left, y, chars[5]);
        draw(right, y, chars[5]);
    }
    draw(left, top, chars[0]);
    draw(right, top, chars[1]);
    draw(left, bottom, chars[2]);
    draw(right, bottom, chars[3]);

    // Uses `style`, not `edge` — the title takes the node's own fg, not the
    // border's.
    if let Some(title) = &node.title
        && node.lw > 4
    {
        let inset = format!(
            " {} ",
            truncate_text(
                title,
                usize::try_from((node.lw - 6).max(0)).unwrap_or(0),
                Truncate::End
            )
        );
        canvas.write((left + 2, top), &inset, style);
    }
}

/// All cells of the buffer.
fn screen_of(buffer: &ScreenBuffer) -> Clip {
    Clip {
        x: 0,
        y: 0,
        right: buffer.width,
        bottom: buffer.height,
    }
}

/// Clears both cells of the wide glyph that has `column` as its second one. A new glyph from
/// there on, or up to there, would leave one half of it: the terminal still draws both, and
/// all that comes after in the row moves.
fn cut(buffer: &mut ScreenBuffer, row: i32, column: i32) {
    if column <= 0 || column >= buffer.width {
        return;
    }
    let second = index(buffer, row, column);
    if buffer.chars[second].is_empty() {
        buffer.chars[second - 1] = " ".to_string();
        buffer.chars[second] = " ".to_string();
    }
}

/// The buffer, and the area of it that a node can draw in.
pub(crate) struct Canvas<'frame> {
    pub(crate) buffer: &'frame mut ScreenBuffer,
    pub(crate) clip: Clip,
}

impl Canvas<'_> {
    pub(crate) fn fill(&mut self, area: Clip, style: Style) {
        let area = area.intersect(self.clip).intersect(screen_of(self.buffer));
        if area.x >= area.right {
            return;
        }
        for row in area.y..area.bottom {
            cut(self.buffer, row, area.x);
            cut(self.buffer, row, area.right);
            for col in area.x..area.right {
                set(self.buffer, (row, col), " ", style);
            }
        }
    }

    /// The wide-character handling: writes one grapheme cluster, and — for a
    /// two-cell-wide one — a continuation cell (`''`) carrying the *same*
    /// style, which matters for the diff's cell-equality test. A wide glyph
    /// clipped at the right edge downgrades its lead cell to a space, matching
    /// what a terminal itself does.
    pub(crate) fn put(
        &mut self,
        (x, y): (i32, i32),
        (cluster, width): (&str, usize),
        style: Style,
    ) {
        let clip = self.clip.intersect(screen_of(self.buffer));
        if !clip.contains(x, y) {
            return;
        }
        cut(self.buffer, y, x);
        if width != 2 {
            cut(self.buffer, y, x + 1);
            set(self.buffer, (y, x), cluster, style);
        } else if clip.contains(x + 1, y) {
            cut(self.buffer, y, x + 2);
            set(self.buffer, (y, x), cluster, style);
            set(self.buffer, (y, x + 1), "", style);
        } else {
            cut(self.buffer, y, x + 1);
            set(self.buffer, (y, x), " ", style);
        }
    }

    /// Clusters left of `clip.x` are dropped by `put` but still advance
    /// `column` — correct for a horizontally-scrolled/clipped line.
    fn write(&mut self, (x, y): (i32, i32), text: &str, style: Style) {
        if y < self.clip.y || y >= self.clip.bottom {
            return;
        }
        let mut column = x;
        for cluster in graphemes(text) {
            let width = char_width(cluster);
            // A control character would reach the terminal as a command, and a bidi one would
            // turn the text around. Here, so that no field of a screen can forget it.
            if width == 0 || cluster.chars().any(is_unsafe_to_show) {
                continue; // never advances the column
            }
            if column >= self.clip.right {
                break;
            }
            self.put((column, y), (cluster, width), style);
            column += i32::try_from(width).unwrap_or(0);
        }
    }
}

fn is_unsafe_to_show(character: char) -> bool {
    character.is_control() || matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn set(buffer: &mut ScreenBuffer, (row, column): (i32, i32), cluster: &str, style: Style) {
    let i = index(buffer, row, column);
    buffer.chars[i].clear();
    buffer.chars[i].push_str(cluster);
    buffer.fg[i] = style.fg;
    buffer.bg[i] = style.bg;
    buffer.attrs[i] = style.attrs;
}

pub(crate) fn index(buffer: &ScreenBuffer, row: i32, col: i32) -> usize {
    usize::try_from(row * buffer.width + col).expect("caller has already bounds-checked row/col")
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::{ScreenBuffer, paint};
    use crate::tui::arena::Arena;
    use crate::tui::tag::Tag;
    use crate::tui::truncate::Truncate;
    use crate::tui::width;
    #[test]
    fn a_text_node_writes_its_content_into_the_buffer() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Text);
        {
            let n = arena.node_mut(root);
            n.text = Some("hi".to_string());
            n.lx = 0;
            n.ly = 0;
            n.lw = 5;
            n.lh = 1;
            n.lines = Some(vec!["hi".to_string()]);
        }
        let mut buffer = ScreenBuffer::new(5, 1);
        paint(&mut buffer, &arena, root);
        assert_eq!(buffer.chars[0], "h", "the first cell holds h");
        assert_eq!(buffer.chars[1], "i", "the second cell holds i");
        assert_eq!(buffer.chars[2], " ", "the third cell holds a space");
    }

    #[test]
    fn control_and_bidi_characters_of_a_text_and_a_title_reach_no_cell() {
        let mut buffer = ScreenBuffer::new(12, 2);
        let clip = super::screen_of(&buffer);
        let mut canvas = super::Canvas {
            buffer: &mut buffer,
            clip,
        };
        let hostile = "a\u{1b}[2J\u{202e}b\r\n\u{9b}\u{2066}c\u{7}";
        canvas.write((0, 0), hostile, super::ROOT_STYLE);
        let shown: String = buffer.chars[..12].concat();
        assert_eq!(
            shown.trim_end(),
            "a[2Jbc",
            "what is left of an escape sequence is plain text"
        );
        assert!(
            !buffer.chars.concat().chars().any(super::is_unsafe_to_show),
            "no cell holds one"
        );
    }

    #[test]
    fn a_background_color_fills_the_whole_border_box() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Div);
        {
            let n = arena.node_mut(root);
            n.bg = 1;
            n.lx = 0;
            n.ly = 0;
            n.lw = 3;
            n.lh = 2;
        }
        let mut buffer = ScreenBuffer::new(3, 2);
        paint(&mut buffer, &arena, root);
        for bg in &buffer.bg {
            assert_eq!(
                *bg, 1,
                "the padding and the border cells belong to the box too"
            );
        }
    }

    #[test]
    fn a_wide_glyph_writes_a_continuation_cell() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Text);
        {
            let n = arena.node_mut(root);
            n.text = Some("字a".to_string());
            n.lx = 0;
            n.ly = 0;
            n.lw = 5;
            n.lh = 1;
            n.lines = Some(vec!["字a".to_string()]);
        }
        let mut buffer = ScreenBuffer::new(5, 1);
        paint(&mut buffer, &arena, root);
        assert_eq!(
            width::string_width(&buffer.chars[0]),
            2,
            "a wide glyph is two cells wide"
        );
        assert_eq!(
            buffer.chars[1], "",
            "a wide glyph leaves a continuation cell"
        ); // continuation
        assert_eq!(
            buffer.chars[2], "a",
            "the cell after the continuation holds a"
        );
    }

    #[test]
    fn text_clipped_at_the_right_edge_still_advances_by_full_width() {
        let mut arena = Arena::new();
        let root = arena.create(Tag::Text);
        {
            let n = arena.node_mut(root);
            n.text = Some("toolong".to_string());
            n.lx = 0;
            n.ly = 0;
            n.lw = 3;
            n.lh = 1;
            n.truncate = Truncate::None;
            n.lines = Some(vec!["toolong".to_string()]);
        }
        let mut buffer = ScreenBuffer::new(3, 1);
        paint(&mut buffer, &arena, root);
        assert_eq!(
            buffer.chars,
            vec!["t", "o", "o"],
            "clusters past the clip are dropped, not moved"
        );
    }

    #[test]
    fn a_glyph_over_one_half_of_a_wide_one_clears_the_other_half() {
        for (column, expected) in [(0, ["a", " ", "z"]), (1, [" ", "a", "z"])] {
            let mut buffer = super::ScreenBuffer::new(3, 1);
            let clip = super::screen_of(&buffer);
            let mut canvas = super::Canvas {
                buffer: &mut buffer,
                clip,
            };
            canvas.write((0, 0), "\u{65e5}z", super::ROOT_STYLE);
            canvas.write((column, 0), "a", super::ROOT_STYLE);
            assert_eq!(
                buffer.chars, expected,
                "no half of a wide glyph stays behind"
            );
        }
    }
}
