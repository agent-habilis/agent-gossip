//! Ties [`reactive`], [`component`](crate::component),
//! [`reconcile`], and a [`Host`]
//! together into a running app. The root is mounted the same way any
//! nested [`crate::view::View::component`] is — a
//! [`ComponentMount`](crate::component_mount::ComponentMount) — so [`Runtime::tick`]'s dirty-set walk
//! treats the whole tree uniformly: whichever instance's own signal
//! changed is the one that re-renders, root or nested, ancestor or leaf.

use std::collections::HashSet;
use std::{fmt, mem};

use crate::component::ComponentBox;
use crate::host::Host;
use crate::mounted::Mounted;
use crate::subscriber_id::SubscriberId;
use crate::{reactive, reconcile, tui};

/// A running app.
pub struct Runtime<Backend: Host> {
    host: Backend,
    root: Backend::Node,
    mounted: Mounted<Backend::Node>,
    clock: i32,
}

// Manual, so a `Host` backend need not implement `Debug` to make a `Runtime` printable.
impl<Backend: Host> fmt::Debug for Runtime<Backend> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Runtime").finish_non_exhaustive()
    }
}

impl<Backend: Host> Runtime<Backend> {
    /// Mounts `component` as the root component and does the first render.
    pub fn new(mut host: Backend, root: Backend::Node, component: ComponentBox) -> Self {
        let mounted = reconcile::mount_root(&mut host, root, component);
        Self {
            host,
            root,
            mounted,
            clock: 0,
        }
    }

    /// Sets the step of the animations for the next frame. Each step moves them by
    /// one cell. It does not render a component.
    pub fn set_clock(&mut self, clock: i32) {
        self.clock = clock;
    }

    #[must_use]
    pub fn host(&self) -> &Backend {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut Backend {
        &mut self.host
    }

    /// Re-renders and patches whichever instances (root, nested, or both)
    /// have a signal change queued since the last call — see the module
    /// doc. Returns whether anything was queued at all, i.e. whether a
    /// repaint might be needed.
    pub fn tick(&mut self) -> bool {
        let dirty: HashSet<SubscriberId> = reactive::take_queue().collect();
        if dirty.is_empty() {
            return false;
        }
        let old = self.take_mounted();
        self.mounted = reconcile::patch_dirty(&mut self.host, self.root, old, &dirty);
        true
    }

    fn take_mounted(&mut self) -> Mounted<Backend::Node> {
        // `Mounted` has no `Default`/empty state to swap in temporarily,
        // so this exists to move it out of `&mut self` for `patch_dirty`'s
        // by-value signature without a placeholder allocation.
        mem::replace(&mut self.mounted, Mounted::Hole(self.root))
    }
}

impl Runtime<tui::tui_host::TuiHost> {
    /// Convenience for the terminal backend: builds a `TuiHost`, creates
    /// its root node, and mounts `component` — the one-liner a real terminal
    /// app calls.
    #[must_use]
    pub fn terminal(component: ComponentBox) -> Self {
        let mut host = tui::tui_host::TuiHost::new();
        let root = host.create_root();
        Self::new(host, root, component)
    }
}

/// The sequencing a real terminal app uses each frame: layout (needs
/// `&mut` for the measure cache), then paint (read-only), then diff
/// against the previous frame (`None` on the first call). A free function
/// rather than a `Runtime` method, because layout needs `&mut
/// runtime.host_mut().arena` while paint only needs `&runtime.host().arena`
/// — a method taking `&mut self` throughout would over-borrow for no
/// reason paint actually needs.
pub fn render_frame(
    runtime: &mut Runtime<tui::tui_host::TuiHost>,
    layout_state: &mut tui::layout_state::LayoutState,
    previous: Option<&tui::screen_buffer::ScreenBuffer>,
    (width, height): (i32, i32),
) -> (String, tui::screen_buffer::ScreenBuffer) {
    let root = runtime.root;
    layout_state.layout(&mut runtime.host_mut().arena, root, (width, height));
    let mut buffer = tui::screen_buffer::ScreenBuffer::new(width, height);
    buffer.clock = runtime.clock;
    tui::paint::paint(&mut buffer, &runtime.host().arena, root);
    let bytes = tui::diff::diff(previous, &buffer);
    (bytes, buffer)
}

#[cfg(test)]
mod tests {
    use std::{cell, rc};

    use crate::component::{ComponentBox, Step};
    use crate::runtime::Runtime;
    use crate::signal::Signal;
    use crate::style::{Attrs, Color};
    use crate::tui::layout_state::LayoutState;
    use crate::tui::screen_buffer::ScreenBuffer;
    use crate::tui::tui_host::TuiHost;
    use crate::view::{
        AlignItems, Animation, Border, DivProps, FlexDirection, Position, Side, TextProps, View,
        Wire,
    };
    fn counter(count: Signal<i32>) -> ComponentBox {
        Box::pin(
            #[coroutine]
            static move || {
                loop {
                    let text = View::text(&format!("count is {}", count.get()));
                    yield Step::View(View::div(DivProps::default(), vec![text]));
                }
            },
        )
    }

    #[test]
    fn a_running_app_repaints_only_after_a_signal_changes() {
        let count = Signal::new(0);
        let mut app = Runtime::terminal(counter(count.clone()));

        let mut layout_state = LayoutState::new();
        let (first_bytes, first_buffer) =
            super::render_frame(&mut app, &mut layout_state, None, (20, 1));
        assert!(
            first_bytes.contains("count is 0"),
            "the first frame shows the initial count"
        );
        assert_eq!(
            row_text(&first_buffer).trim_end(),
            "count is 0",
            "the first buffer reads count is 0"
        );

        // No signal change: tick reports nothing to repaint.
        assert!(!app.tick(), "no repaint happens before a signal changes");

        count.set(9);
        assert!(app.tick(), "a repaint happens after a signal changes");
        // The diff against `first_buffer` is deliberately minimal — only
        // the changed digit is re-emitted, not the whole string — so the
        // real assertion is against the freshly painted buffer, not the
        // diff bytes.
        let (second_bytes, second_buffer) =
            super::render_frame(&mut app, &mut layout_state, Some(&first_buffer), (20, 1));
        assert!(
            second_bytes.contains('9'),
            "the second frame shows the changed digit"
        );
        assert!(
            !second_bytes.contains("count is 9"),
            "the second frame does not show the old count"
        ); // the unchanged prefix is not re-emitted
        assert_eq!(
            row_text(&second_buffer).trim_end(),
            "count is 9",
            "the second buffer reads the new count"
        );
    }

    fn parent(renders: rc::Rc<cell::RefCell<i32>>, child_count: Signal<i32>) -> ComponentBox {
        Box::pin(
            #[coroutine]
            static move || {
                loop {
                    *renders.borrow_mut() += 1;
                    let nested = View::component(child_component, child_count.clone());
                    yield Step::View(View::div(DivProps::default(), vec![nested]));
                }
            },
        )
    }

    #[test]
    fn a_nested_components_own_signal_change_never_re_renders_its_parent() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let parent_renders = Rc::new(RefCell::new(0));
        let child_count = Signal::new(0);

        let mut app = Runtime::terminal(parent(Rc::clone(&parent_renders), child_count.clone()));

        let mut layout_state = LayoutState::new();
        let (_bytes, buffer) = super::render_frame(&mut app, &mut layout_state, None, (20, 1));
        assert_eq!(
            *parent_renders.borrow(),
            1,
            "the parent renders only on the first frame"
        );
        assert_eq!(
            row_text(&buffer).trim_end(),
            "child sees 0",
            "the nested buffer shows the updated child text"
        );

        // The CHILD's own signal changes — the parent must not be stepped
        // again; only the child re-renders.
        child_count.set(7);
        assert!(app.tick(), "the tick after the child change repaints");
        assert_eq!(
            *parent_renders.borrow(),
            1,
            "parent re-rendered when only the child's signal changed"
        );

        let (_, new_buffer) =
            super::render_frame(&mut app, &mut layout_state, Some(&buffer), (20, 1));
        assert_eq!(
            row_text(&new_buffer).trim_end(),
            "child sees 7",
            "the new buffer shows the updated text"
        );
    }

    fn child_component(count: Signal<i32>) -> ComponentBox {
        Box::pin(
            #[coroutine]
            static move || {
                loop {
                    yield Step::View(View::text(&format!("child sees {}", count.get())));
                }
            },
        )
    }

    /// The screen of one frame, one line per row.
    fn screen(view: fn() -> View, width: i32, height: i32) -> Vec<String> {
        let mut app = Runtime::terminal(Box::pin(
            #[coroutine]
            static move || yield Step::View(view()),
        ));
        let (_, buffer) =
            super::render_frame(&mut app, &mut LayoutState::new(), None, (width, height));
        let width = usize::try_from(width).expect("a test screen has a small width");
        let rows = buffer.chars.chunks(width);
        let rows = rows.map(<[String]>::concat);
        rows.map(|row| row.trim_end().to_owned()).collect()
    }

    #[test]
    fn wires_join_where_they_meet_and_stay_under_later_siblings() {
        let view = || {
            View::div(
                DivProps {
                    flex_grow: 1,
                    ..DivProps::default()
                },
                vec![
                    View::wires(vec![
                        wire(&[(4, 0), (4, 1), (0, 1), (0, 2)], None),
                        wire(&[(4, 0), (4, 1), (8, 1), (8, 2)], None),
                    ]),
                    View::div(
                        DivProps {
                            position: Position::At(7, 2),
                            ..DivProps::default()
                        },
                        vec![View::text("end")],
                    ),
                ],
            )
        };
        assert_eq!(
            screen(view, 10, 3),
            ["    │", "┌───┴───┐", "│      end"],
            "corners and joints of wires merge into box glyphs"
        );
    }

    #[test]
    fn a_rounded_wire_has_round_corners_and_joins_as_before() {
        let view = || {
            let props = DivProps {
                flex_grow: 1,
                ..DivProps::default()
            };
            let rounded = |points: &[(i32, i32)]| Wire {
                rounded: true,
                ..wire(points, None)
            };
            let wires = vec![
                rounded(&[(4, 0), (4, 1), (0, 1), (0, 3), (3, 3)]),
                rounded(&[(4, 0), (4, 1), (8, 1), (8, 3), (5, 3)]),
            ];
            View::div(props, vec![View::wires(wires)])
        };
        let expected = ["    │", "╭───┴───╮", "│       │", "╰─── ───╯"];
        assert_eq!(
            screen(view, 10, 4),
            expected,
            "the wires cross without breaking each other"
        );
    }

    fn wire(points: &[(i32, i32)], animation: Option<Animation>) -> Wire {
        Wire {
            points: points.to_vec(),
            color: Color::Blue,
            animation,
            animation_color: Color::BrightYellow,
            ..Wire::default()
        }
    }

    /// The frames of these wires at some steps of the clock.
    fn frames(wires: &[Wire], size: (i32, i32), clocks: &[i32]) -> Vec<ScreenBuffer> {
        let view_wires = wires.to_vec();
        let mut app = Runtime::terminal(Box::pin(
            #[coroutine]
            static move || {
                let props = DivProps {
                    flex_grow: 1,
                    ..DivProps::default()
                };
                yield Step::View(View::div(props, vec![View::wires(view_wires)]));
            },
        ));
        let mut layout = LayoutState::new();
        let mut render = |clock: &i32| {
            app.set_clock(*clock);
            super::render_frame(&mut app, &mut layout, None, size).1
        };
        clocks.iter().map(&mut render).collect()
    }

    /// A row of a frame: `-` for a dim line, `=` for a line at full strength.
    fn strengths(frame: &ScreenBuffer) -> String {
        let cells = frame.chars.iter().zip(&frame.attrs);
        cells
            .map(|(glyph, attrs)| match (glyph.as_str(), *attrs) {
                ("─", 0) => "=",
                ("─", _) => "-",
                (other, _) => other,
            })
            .collect()
    }

    #[test]
    fn each_animation_goes_from_the_first_point_to_the_last() {
        let cases = [
            (
                Animation::Dots,
                ["•-----------", "-•----------", "--•---------"],
            ),
            (
                Animation::Dashes,
                ["==----==----", "-==----==---", "--==----==--"],
            ),
            (
                Animation::Pulse,
                ["======------", "-======-----", "--======----"],
            ),
        ];
        for (animation, expected) in cases {
            let right = wire(&[(0, 0), (11, 0)], Some(animation));
            let shown = frames(&[right], (12, 1), &[0, 1, 2]);
            let rows: Vec<String> = shown.iter().map(strengths).collect();
            assert_eq!(rows, expected, "{animation:?}");
            assert!(shown[0].animated, "a moving wire asks for more frames");

            // The other way, with a point in the middle: a mirror image.
            let left = wire(&[(11, 0), (6, 0), (0, 0)], Some(animation));
            let reversed = |frame| strengths(frame).chars().rev().collect();
            let mirrored: Vec<String> = frames(&[left], (12, 1), &[0, 1, 2])
                .iter()
                .map(reversed)
                .collect();
            assert_eq!(mirrored, expected, "{animation:?}");
        }
    }

    #[test]
    fn a_dot_takes_two_steps_for_a_row_and_one_for_a_column() {
        // Right, down, and right again.
        let dots = wire(&[(0, 0), (2, 0), (2, 2), (4, 2)], Some(Animation::Dots));
        let clocks: Vec<i32> = (0..9).collect();
        let cells: Vec<Vec<usize>> = frames(&[dots], (5, 3), &clocks)
            .iter()
            .map(|frame| {
                let shown = frame.chars.iter().enumerate();
                let moving = shown.filter(|(_, glyph)| glyph.as_str() == "•");
                moving.map(|(index, _)| index).collect()
            })
            .collect();
        assert_eq!(
            cells,
            [[0], [1], [2], [7], [7], [12], [12], [13], [14]],
            "always one dot, also at the corners"
        );
    }

    #[test]
    fn only_the_part_that_moves_has_the_animation_color() {
        let dots = wire(&[(0, 0), (4, 0)], Some(Animation::Dots));
        let shown = &frames(&[dots], (5, 1), &[2])[0];
        let (blue, yellow) = (Color::Blue.packed(), Color::BrightYellow.packed());
        assert_eq!(
            shown.fg,
            [blue, blue, yellow, blue, blue],
            "each wire keeps its color where they do not share a cell"
        );
    }

    #[test]
    fn an_animated_wire_does_not_dim_a_still_one_in_the_same_cells() {
        let still = wire(&[(0, 0), (4, 0)], None);
        let dashes = wire(&[(0, 0), (4, 0)], Some(Animation::Dashes));
        for wires in [[still.clone(), dashes.clone()], [dashes, still]] {
            let shown = &frames(&wires, (5, 1), &[0])[0];
            assert_eq!(
                strengths(shown),
                "=====",
                "a solid wire has one strength all along"
            );
            let (blue, yellow) = (Color::Blue.packed(), Color::BrightYellow.packed());
            assert_eq!(
                shown.fg,
                [yellow, yellow, blue, blue, blue],
                "the later wire wins only the cells it covers"
            );
        }
    }

    #[test]
    fn endpoints_go_over_each_wire_and_the_animation_does_not_change_them() {
        let ends = Wire {
            start: Some('○'),
            end: Some('▶'),
            ..wire(&[(1, 0), (4, 0)], Some(Animation::Pulse))
        };
        let other = wire(&[(0, 0), (5, 0)], None);
        for frame in frames(&[ends.clone(), other], (6, 1), &[0, 1, 12]) {
            assert_eq!(
                frame.chars.concat(),
                "─○──▶─",
                "the arrow and the dot are drawn over the line"
            );
            for index in [1, 4] {
                assert_eq!(
                    (frame.fg[index], frame.attrs[index]),
                    (Color::Blue.packed(), 0),
                    "the dot has the color of its wire and is not dim"
                );
            }
        }

        let wide = Wire {
            end: Some('界'),
            ..ends
        };
        let shown = &frames(&[wide], (6, 1), &[0])[0];
        assert_eq!(shown.chars.concat(), " ○─── ", "it keeps the line");
    }

    #[test]
    fn a_frame_is_animated_only_with_an_animated_wire_in_view() {
        let still = wire(&[(0, 0), (4, 0)], None);
        let outside = wire(&[(0, 5), (4, 5)], Some(Animation::Pulse));
        assert!(
            !frames(&[still, outside], (5, 2), &[0])[0].animated,
            "a wire that is clipped away asks for no frames"
        );
    }

    #[test]
    fn a_title_is_on_the_top_border_and_gets_cut_if_it_is_too_long() {
        let view = || {
            let props = DivProps {
                border: Border::Round,
                title: Some("laptop".to_owned()),
                ..DivProps::default()
            };
            View::div(props, vec![View::text("hi")])
        };
        assert_eq!(
            screen(view, 14, 3),
            ["╭─ laptop ───╮", "│hi          │", "╰────────────╯"],
            "the title sits in the top border"
        );
        assert_eq!(
            screen(view, 10, 3)[0],
            "╭─ lap… ─╮",
            "a long title is cut before the corner"
        );
    }

    fn bar(side: Side) -> ComponentBox {
        Box::pin(
            #[coroutine]
            static move || {
                let props = DivProps {
                    position: Position::Fixed(side),
                    ..DivProps::default()
                };
                let text = if side == Side::Top { "top" } else { "end" };
                yield Step::View(View::div(props, vec![View::text(text)]));
            },
        )
    }

    #[test]
    fn a_fixed_component_does_not_scroll_and_covers_the_content() {
        // Deep in a div that scrolls and is smaller than the screen.
        let view = || {
            let texts = ["aaaaa", "bbbbb", "ccccc", "ddddd", "eeeee"];
            let mut children = Vec::from(texts.map(View::text));
            children.insert(0, View::component(bar, Side::Bottom));
            children.push(View::component(bar, Side::Top));
            let window = DivProps {
                width: Some(5),
                height: Some(4),
                scroll: (0, 1),
                ..DivProps::default()
            };
            View::div(DivProps::default(), vec![View::div(window, children)])
        };
        assert_eq!(
            screen(view, 8, 4),
            ["top", "ccccc", "ddddd", "end"],
            "the fixed bottom line stays in a low window"
        );
        assert_eq!(
            screen(view, 8, 6),
            ["top", "ccccc", "ddddd", "eeeee", "", "end"],
            "free rows go above the fixed line"
        );
    }

    #[test]
    fn scroll_moves_the_children_and_the_box_clips_them() {
        let view = || {
            let content = View::div(
                DivProps {
                    position: Position::At(0, 0),
                    width: Some(8),
                    height: Some(4),
                    border: Border::Single,
                    ..DivProps::default()
                },
                vec![View::text("abcdef"), View::text("ghijkl")],
            );
            let window = DivProps {
                width: Some(5),
                height: Some(3),
                scroll: (2, 1),
                ..DivProps::default()
            };
            View::div(
                DivProps {
                    align_items: AlignItems::FlexStart,
                    ..DivProps::default()
                },
                vec![View::div(window, vec![content])],
            )
        };
        assert_eq!(
            screen(view, 9, 4),
            ["bcdef", "hijkl", "─────", ""],
            "the offset moves the content, not the border"
        );
    }

    fn frame(app: &mut Runtime<TuiHost>, shown: Option<&ScreenBuffer>) -> (String, ScreenBuffer) {
        super::render_frame(app, &mut LayoutState::new(), shown, (6, 3))
    }

    #[test]
    fn colors_and_attributes_reach_the_cells_and_a_new_color_repaints() {
        let color = Signal::new(Color::Magenta);
        let text_color = color.clone();
        let mut app = Runtime::terminal(Box::pin(
            #[coroutine]
            static move || {
                loop {
                    let text = TextProps {
                        fg: text_color.get(),
                        attrs: Attrs::BOLD | Attrs::UNDERLINE,
                        ..TextProps::default()
                    };
                    let square = DivProps {
                        border: Border::Single,
                        border_fg: Color::Red,
                        fg: Color::Green,
                        bg: Color::BrightWhite,
                        ..DivProps::default()
                    };
                    yield Step::View(View::div(
                        square,
                        vec![View::div(
                            DivProps {
                                flex_direction: FlexDirection::Row,
                                ..DivProps::default()
                            },
                            vec![View::styled_text(text, "ab"), View::text("cd")],
                        )],
                    ));
                }
            },
        ));
        let (_, first) = frame(&mut app, None);
        let cell = |buffer: &ScreenBuffer, index: usize| {
            (buffer.fg[index], buffer.bg[index], buffer.attrs[index])
        };
        let bg = Color::BrightWhite.packed();
        let bold_underline = (Attrs::BOLD | Attrs::UNDERLINE).bits();
        assert_eq!(cell(&first, 0), (Color::Red.packed(), bg, 0), "border");
        assert_eq!(
            cell(&first, 7),
            (Color::Magenta.packed(), bg, bold_underline),
            "styled text on the background of its box"
        );
        assert_eq!(
            cell(&first, 9),
            (Color::Green.packed(), bg, 0),
            "plain text takes the color of its box"
        );

        color.set(Color::BrightBlue);
        assert!(app.tick(), "the signal changed, so a tick has work");
        let (bytes, _) = frame(&mut app, Some(&first));
        assert!(bytes.contains("ab") && !bytes.contains("cd"), "{bytes:?}");
        assert!(bytes.contains("94"), "{bytes:?}");
    }

    fn row_text(buffer: &ScreenBuffer) -> String {
        buffer
            .chars
            .iter()
            .map(|cell| if cell.is_empty() { "" } else { cell.as_str() })
            .collect()
    }

    #[test]
    fn a_wire_is_dim_as_it_says_and_else_only_with_an_animation() {
        let dots = Some(Animation::Dots);
        for (animation, dim, expected) in [
            (None, None, false),
            (None, Some(true), true),
            (dots, None, true),
            (dots, Some(false), false),
        ] {
            let line = Wire {
                dim,
                ..wire(&[(0, 0), (9, 0)], animation)
            };
            let frame = &frames(&[line], (10, 1), &[0])[0];
            let cells = frame.chars.iter().zip(&frame.attrs);
            let rest: Vec<bool> = cells
                .filter(|(cell, _)| *cell == "─")
                .map(|(_, attrs)| *attrs & Attrs::DIM.bits() != 0)
                .collect();
            assert!(rest.len() > 5, "the line has parts that do not move");
            assert!(
                rest.iter().all(|is_dim| *is_dim == expected),
                "{animation:?} {dim:?}: {rest:?}"
            );
        }
    }
}
