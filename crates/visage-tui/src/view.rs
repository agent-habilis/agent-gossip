//! What a component yields: what to show, not how. Sizes are cells, with no
//! percentages.

use std::fmt;
use std::rc::Rc;

use crate::component::ComponentBox;
use crate::style::{Attrs, Color};
/// The main axis of a div: the direction in which its children go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexDirection {
    Row,
    /// The default here, as a block in CSS.
    #[default]
    Column,
}

/// What to do with children that do not fit on the main axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    /// They continue on more lines.
    Wrap,
}

/// Where the free space of the main axis goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JustifyContent {
    #[default]
    FlexStart,
    Center,
    FlexEnd,
    /// Between the children, and none at the ends.
    SpaceBetween,
    /// The same at both sides of each child: half as much at the ends.
    SpaceAround,
    /// The same between the children and at the ends.
    SpaceEvenly,
}

/// Where a child goes on the cross axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignItems {
    FlexStart,
    Center,
    FlexEnd,
    /// Fills the cross axis, if the child has no size of its own there.
    #[default]
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Border {
    #[default]
    None,
    Single,
    Round,
    Double,
    Bold,
    Ascii,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Padding {
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
    pub left: u16,
}

impl Padding {
    #[must_use]
    pub fn all(n: u16) -> Self {
        Self {
            top: n,
            right: n,
            bottom: n,
            left: n,
        }
    }
}

/// Where a div goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Position {
    /// After the sibling before it, on the main axis of the parent.
    #[default]
    Flow,
    /// Out of the flow, at this `(x, y)` from the top-left cell of the parent's
    /// content. It moves with the scroll of the parent.
    At(i32, i32),
    /// Out of the flow, at one side of the screen, as wide as the screen. It does
    /// not scroll, and it covers what is under it, as `position: fixed` in CSS. The
    /// content does not make room for it: give that a padding.
    Fixed(Side),
}

/// A side of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Top,
    Bottom,
}

/// The props of a div: a flexbox that holds any views, also components. `width` and
/// `height` are in cells, and `None` takes the size of the content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DivProps {
    pub width: Option<u16>,
    pub height: Option<u16>,
    pub padding: Padding,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub justify_content: JustifyContent,
    pub align_items: AlignItems,
    /// The free cells between two children, and between two lines of them.
    pub gap: u16,
    /// The cells that this div has on the main axis of its parent before `flex_grow` and
    /// `flex_shrink` share what is left, as `flex-basis` in CSS. `None` takes its size there, or
    /// that of its content.
    pub flex_basis: Option<u16>,
    /// The part of the free space of the parent that this div takes, in proportion
    /// to its siblings. 0 takes none.
    pub flex_grow: u16,
    /// As `flex_grow`, for the space that is missing, and also in proportion to the
    /// size. The default is 0, not 1 as in CSS: a row of text that shrinks is gone.
    pub flex_shrink: u16,
    /// Goes before the `align_items` of the parent.
    pub align_self: Option<AlignItems>,
    pub border: Border,
    /// Shown on the top border, near the left corner, in the color of the content.
    /// `…` is at its end if the border is too short for it.
    pub title: Option<String>,
    /// The color of the border. [`Color::Inherit`] takes `fg`.
    pub border_fg: Color,
    /// The color of the content: text, lines, and the boxes in it.
    pub fg: Color,
    /// Fills the box, with its border.
    pub bg: Color,
    /// Added to the attributes of the parents, for the border and the content.
    pub attrs: Attrs,
    pub position: Position,
    /// Moves the children by `(-x, -y)` cells. The box clips them, so this is
    /// all that scrolling is.
    pub scroll: (i32, i32),
}

/// How a text looks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextProps {
    pub fg: Color,
    pub bg: Color,
    /// Added to the attributes of the parents.
    pub attrs: Attrs,
}

/// A nested component: its own independent component, mounted (or
/// reused) as a first-class part of the tree — this is what makes
/// children components too, matching `visage-dom`'s `comp` fiber, rather
/// than plain declarative data the parent alone re-renders wholesale.
///
/// `type_key` is how the reconciler decides "the same component slot as
/// last render" (reuse the already-running instance, preserving its own
/// signal state) from "a different one" (tear down, mount fresh) — see
/// [`View::component`] for where it comes from and why a bare closure
/// can't serve this role in Rust the way a component's function
/// reference does in JS.
pub struct ComponentView {
    pub(crate) type_key: usize,
    pub(crate) build: Box<dyn FnOnce() -> ComponentBox>,
}

/// A line from its first point to its last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wire {
    /// `(x, y)` from the top-left cell of the parent's content. Two points next to
    /// each other share their x or their y.
    pub points: Vec<(i32, i32)>,
    pub color: Color,
    /// Shown at the first point in place of the line, such as `○`. It has the color
    /// of the wire, and an animation does not change it. A character that is not one
    /// cell wide is not shown.
    pub start: Option<char>,
    /// As `start`, at the last point, such as `▼`.
    pub end: Option<char>,
    /// Shows a flow from the first point to the last.
    pub animation: Option<Animation>,
    /// The color of the part that moves. [`Color::Inherit`] takes `color`.
    pub animation_color: Color,
    /// Whether the part that does not move is dim. With `None`, it is dim only if there is an
    /// animation.
    pub dim: Option<bool>,
    /// Whether the corners are round. There are no characters for round places where lines join.
    pub rounded: bool,
}

/// How a [`Wire`] shows its flow. Wires that start at the same point move
/// together, so they also look right where they share cells. A flow has the same speed
/// up and down as to the sides: it stays in a cell for longer there, as a cell is
/// higher than it is wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Animation {
    /// Small dots, far from each other, go along the line.
    Dots,
    /// Short parts of the line light up, one after the other.
    Dashes,
    /// One long part of the line lights up, with a pause after it.
    Pulse,
}

/// A declarative view tree, as produced by a component. Not `Clone` as a
/// whole (`Component` owns a one-shot builder closure, consumed exactly
/// once when it's actually mounted) — nothing in this crate needs to
/// clone a whole `View`; `patch()` takes one by reference and clones only
/// `Text`/`Box`'s own inner fields (`Rc<str>`, `DivProps`) where needed.
#[derive(Debug)]
pub enum View {
    Text(TextProps, Rc<str>),
    Div(DivProps, Vec<View>),
    /// Lines between points, under the siblings that come after it. Takes no
    /// room in the flow. Where lines meet they join: `┴`, `┬`, `┼`.
    Wires(Rc<[Wire]>),
    /// A `null`/`false` child — occupies nothing, matches `#hole`.
    Hole,
    Component(ComponentView),
}

impl fmt::Debug for ComponentView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComponentView")
            .field("type_key", &self.type_key)
            .finish_non_exhaustive()
    }
}

impl View {
    #[must_use]
    pub fn text(value: &str) -> Self {
        Self::styled_text(TextProps::default(), value)
    }

    #[must_use]
    pub fn styled_text(props: TextProps, value: &str) -> Self {
        View::Text(props, Rc::from(value))
    }

    #[must_use]
    pub fn wires(wires: Vec<Wire>) -> Self {
        View::Wires(Rc::from(wires))
    }

    #[must_use]
    pub fn div(props: DivProps, children: Vec<View>) -> Self {
        View::Div(props, children)
    }

    /// Produces a nested component: `component_fn` is a plain function
    /// (never a closure) so its pointer is stable across every render —
    /// the same identity JS gets for free by comparing a component's
    /// function reference. `props` is captured once, at the moment this
    /// component is first mounted; a parent re-rendering with the *same*
    /// `component_fn` reuses the already-running child instance as-is
    /// and does not feed it new props. Ongoing data
    /// into an already-mounted child flows through a shared [`Signal`]
    /// captured by both sides, the same as any other reactive read.
    ///
    /// [`Signal`]: crate::signal::Signal
    pub fn component<Props: 'static>(
        component_fn: fn(Props) -> ComponentBox,
        props: Props,
    ) -> Self {
        View::Component(ComponentView {
            type_key: component_fn as usize,
            build: Box::new(move || component_fn(props)),
        })
    }
}
