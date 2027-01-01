//! The parts that the boxes of the screen have in common.

use visage_tui::tui::width;
use visage_tui::{
    Attrs, Border, Color, DivProps, FlexDirection, JustifyContent, Padding, Position, TextProps,
    View,
};

/// The border of the selected peer. No other card and no line has this color.
pub(crate) const SELECTED: Color = Color::BrightMagenta;

/// A box with a pill on its top border. With no height it takes the rows that its siblings leave.
pub(crate) fn panel(title: &Pill, height: Option<u16>, padding: Padding, rows: Vec<View>) -> View {
    let flex = u16::from(height.is_none());
    let outer = DivProps {
        height,
        flex_grow: flex,
        flex_shrink: flex,
        ..DivProps::default()
    };
    let bordered = DivProps {
        flex_grow: 1,
        flex_shrink: 1,
        border: Border::Round,
        border_fg: title.color,
        padding,
        ..DivProps::default()
    };
    let on_border = DivProps {
        position: Position::At(2, 0),
        ..DivProps::default()
    };
    let title = View::div(on_border, vec![title.view()]);
    View::div(outer, vec![View::div(bordered, rows), title])
}

/// Takes the free cells of its parent, and cuts what does not fit.
pub(crate) fn flexible(views: Vec<View>) -> View {
    let props = DivProps {
        flex_grow: 1,
        flex_shrink: 1,
        ..DivProps::default()
    };
    View::div(props, views)
}

/// One of the boxes that are side by side. Each has the same part of the row, whatever it holds.
pub(crate) fn half(view: View) -> View {
    let props = DivProps {
        flex_basis: Some(0),
        flex_grow: HALVES[0],
        ..DivProps::default()
    };
    View::div(props, vec![view])
}

/// The `flex_grow` of the two boxes that are side by side.
pub(crate) const HALVES: [u16; 2] = [1, 1];

/// A cell of a table.
pub(crate) fn column(width: u16, view: View) -> View {
    let props = DivProps {
        width: Some(width),
        ..DivProps::default()
    };
    View::div(props, vec![view])
}

pub(crate) fn styled(fg: Color, attrs: Attrs, value: &str) -> View {
    let props = TextProps {
        fg,
        attrs,
        ..TextProps::default()
    };
    View::styled_text(props, value)
}

pub(crate) fn text(fg: Color, value: &str) -> View {
    styled(fg, Attrs::NONE, value)
}

pub(crate) fn row(gap: u16, views: Vec<View>) -> View {
    let props = DivProps {
        flex_direction: FlexDirection::Row,
        gap,
        ..DivProps::default()
    };
    View::div(props, views)
}

// The ends and the icons of the pills are those of agent-statusline.
const PILL_LEFT: &str = "\u{e0b6}";
const PILL_RIGHT: &str = "\u{e0b4}";

/// A text on a color with round ends, and maybe a second one on a darker color after it.
pub(crate) struct Pill {
    pub left: String,
    pub color: Color,
    pub right: Option<(String, Color)>,
}

impl Pill {
    pub(crate) fn one(left: impl Into<String>, color: Color) -> Self {
        Self {
            left: left.into(),
            color,
            right: None,
        }
    }

    pub(crate) fn width(&self) -> usize {
        // Each text has a space at both sides and an end after it.
        let right = self.right.as_ref();
        let right = right.map_or(0, |(text, _)| width::string_width(text) + 3);
        1 + width::string_width(&self.left) + 3 + right
    }

    pub(crate) fn view(&self) -> View {
        let part = |fg, bg, value: &str| {
            let props = TextProps {
                fg,
                bg,
                ..TextProps::default()
            };
            View::styled_text(props, value)
        };
        let mut parts = vec![
            part(self.color, Color::Inherit, PILL_LEFT),
            part(Color::Black, self.color, &format!(" {} ", self.left)),
        ];
        if let Some((text, color)) = &self.right {
            parts.push(part(self.color, *color, PILL_RIGHT));
            parts.push(part(Color::Black, *color, &format!(" {text} ")));
            parts.push(part(*color, Color::Inherit, PILL_RIGHT));
        } else {
            parts.push(part(self.color, Color::Inherit, PILL_RIGHT));
        }
        row(0, parts)
    }
}

/// The cells of a name box that are not its name: the sides, the icon and the space after it.
pub(crate) const BOX_SIDES: usize = 4;

/// The rows of a name box with a second line. One without it has 1 row less.
pub(crate) const BOX_ROWS: i32 = 4;

/// Where a line joins a name box.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Joint {
    /// At the top and at the bottom, this many columns after the left side.
    Ends(usize),
    /// At both sides.
    Sides,
}

/// An icon and a text in a round box with no padding, all of one color, and maybe a second line.
pub(crate) fn name_box(
    color: Color,
    first: (char, &str),
    second: Option<(char, &str)>,
    joint: Joint,
) -> View {
    let told = [Some(first), second];
    let widths = told
        .iter()
        .flatten()
        .map(|(_, value)| width::string_width(value));
    let texts = widths.max().unwrap_or(0);
    let inner = BOX_SIDES - 2 + texts;
    let edge = |left: char, joined: char, right: char| {
        let is_joined = |at| matches!(joint, Joint::Ends(joint) if joint == at);
        let middle = (0..inner).map(|at| if is_joined(at) { joined } else { '─' });
        let middle: String = middle.collect();
        text(color, &format!("{left}{middle}{right}"))
    };
    let line = |(icon, value): (char, &str), left: &str, right: &str| {
        let padding = " ".repeat(texts - width::string_width(value));
        row(
            0,
            vec![
                text(color, left),
                styled(color, Attrs::DIM, &format!("{icon} ")),
                text(color, &format!("{value}{padding}")),
                text(color, right),
            ],
        )
    };
    // The line of the connection joins the first line only.
    let (left, right) = match joint {
        Joint::Ends(_) => ("│", "│"),
        Joint::Sides => ("┤", "├"),
    };
    let mut lines = vec![edge('╭', '┴', '╮'), line(first, left, right)];
    lines.extend(second.map(|second| line(second, "│", "│")));
    lines.push(edge('╰', '┬', '╯'));
    let rows = DivProps {
        flex_direction: FlexDirection::Column,
        ..DivProps::default()
    };
    View::div(rows, lines)
}

pub(crate) fn bar(left: View, right: View) -> View {
    let props = DivProps {
        flex_direction: FlexDirection::Row,
        justify_content: JustifyContent::SpaceBetween,
        height: Some(1),
        fg: Color::BrightBlack,
        ..DivProps::default()
    };
    View::div(props, vec![left, right])
}
