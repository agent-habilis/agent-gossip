//! The state of the full-screen view, its keys and its mouse.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::time::Duration;

use visage_tui::terminal::{
    self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind, Size,
};
use visage_tui::tui::layout;
use visage_tui::{ComponentBox, DivProps, Signal, Step, View};

use crate::graph;
use crate::layout::{Card, Label, Layout, Placement, Point, label_columns, label_rows};
use crate::pane::Pane;
use crate::panels::{
    BOX_PADDING, Footer, Kind, PANEL, Room, Selected, events_of, footer, gossip_pill, log,
    log_title, tasks, tasks_of, tasks_title,
};
use crate::source::Source;
use crate::topology::{Peer, Topology};
use crate::widgets::{HALVES, flexible, half, panel, row};

/// The time between two ticks, as in the agent-gossip plugins.
const TICK: Duration = Duration::from_millis(130);
/// With this many columns or more, the tasks and the log are side by side.
const WIDE: i32 = 120;
/// The rows of one key press or one wheel step.
const SCROLL: i32 = 3;
/// Shows `first`, and then what `source` hands out, until the user quits.
///
/// ```no_run
/// use agent_gossip_dash::{mock::Mock, screen};
///
/// let mock = Mock::default();
/// screen::show(mock.topology(), mock)?;
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// # Errors
///
/// When stdin or stdout is not a terminal, or on an I/O error of it.
pub fn show(first: Topology, source: impl Source + 'static) -> io::Result<()> {
    let state = Shown::new(first, source);
    let (shown, ticking) = (state.clone(), state.clone());
    terminal::run_with_ticks(
        |size| screen(shown, size),
        |event, size| on_event(&state, event, size),
        TICK,
        || ticking.tick(),
    )
}

/// The press of the button that is down.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Press {
    mouse: MouseEvent,
    /// The rows scrolled, plus the screen row of the press. Less the row of the mouse later, it
    /// is the new scroll.
    row: i32,
    /// The rows that the user could scroll at the press.
    travel: i32,
}

/// What may move a card.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Bounds {
    /// The keys of the peers, in one order for each snapshot.
    nodes: BTreeSet<String>,
    size: Size,
}

impl Bounds {
    fn new(topology: &Topology, size: Size) -> Self {
        let peers = topology.peers.iter();
        Self {
            nodes: peers.map(|peer| peer.key.clone()).collect(),
            size,
        }
    }
}

#[derive(Clone)]
struct Shown {
    topology: Signal<Rc<Topology>>,
    source: Rc<RefCell<dyn Source>>,
    /// Moves the wave of the tasks.
    tick: Signal<i32>,
    /// The rows that the user has scrolled. Only a user writes them, so that the drawing never
    /// moves a card by itself.
    top: Signal<i32>,
    /// The key of the peer that the user looks at. An index would move to another peer when a
    /// snapshot lists them in another way.
    selected: Signal<Option<String>>,
    /// The box that fills the window, if one does.
    full: Signal<Option<Kind>>,
    /// The entries that the user scrolled past in a list that fills the window.
    skipped: Signal<i32>,
    /// Where the mouse went down, while it is down.
    held: Signal<Option<Press>>,
    /// The mouse moved since the press, so this is no click.
    dragged: Signal<bool>,
    /// Why the last pane did not show, until the next key.
    notice: Signal<Option<&'static str>>,
    /// Where the cards are, from one snapshot to the next.
    placement: Rc<RefCell<Option<Placement>>>,
    /// The nodes and the size of the last scene. A change of one of them may move the cards, and
    /// so it also brings a scroll back to the end of the drawing.
    laid: Rc<RefCell<Option<Bounds>>>,
}

impl Shown {
    fn new(first: Topology, source: impl Source + 'static) -> Self {
        Self {
            topology: Signal::new(Rc::new(first)),
            source: Rc::new(RefCell::new(source)),
            tick: Signal::new(0),
            top: Signal::new(0),
            selected: Signal::new(None),
            full: Signal::new(None),
            skipped: Signal::new(0),
            held: Signal::new(None),
            dragged: Signal::new(false),
            notice: Signal::new(None),
            placement: Rc::default(),
            laid: Rc::default(),
        }
    }

    fn tick(&self) {
        self.tick.set(self.tick.peek() + 1);
        let next = self.source.borrow_mut().poll();
        if let Some(topology) = next {
            self.topology.set(Rc::new(topology));
        }
        let failed = self.source.borrow_mut().pane_failure();
        if let Some(why) = failed {
            self.notice.set(Some(why));
        }
    }

    fn open_pane(&self, pane: Pane) {
        self.source.borrow_mut().open_pane(pane);
    }

    fn open_selected_pane(&self) {
        let topology = self.topology.peek();
        let selected = self.selected.peek();
        let mut peers = topology.peers.iter();
        let peer = peers.find(|peer| Some(&peer.key) == selected.as_ref());
        if let Some(pane) = peer.and_then(Peer::open_pane) {
            self.open_pane(pane);
        }
    }

    fn switch(&self) {
        let next = self.source.borrow_mut().switch();
        if let Some(topology) = next {
            self.placement.take();
            self.topology.set(Rc::new(topology));
            self.top.set(0);
            self.selected.set(None);
        }
    }

    /// What is on the screen now, for the keys and the mouse.
    fn scene(&self, size: Size) -> Scene {
        let topology = self.topology.peek();
        let switches = self.source.borrow().switches();
        let notice = self.notice.peek();
        let view = Viewpoint {
            top: self.top.peek(),
            selected: self.selected.peek(),
            full: self.full.peek(),
            skipped: self.skipped.peek(),
            switches,
            notice,
        };
        Scene::new(topology, view, size, &mut self.placement.borrow_mut())
    }

    /// The scene that the screen draws. It writes the scroll only when the nodes or the size
    /// changed since the last one.
    fn drawn_scene(&self, topology: Rc<Topology>, view: Viewpoint, size: Size) -> Scene {
        let mut scene = Scene::new(topology, view, size, &mut self.placement.borrow_mut());
        let bounds = Bounds::new(&scene.topology, size);
        let last = self.laid.replace(Some(bounds.clone()));
        let is_new = last.is_some_and(|last| last != bounds);
        if is_new && scene.scrolled > scene.travel {
            scene.offset -= scene.scrolled - scene.travel;
            scene.scrolled = scene.travel;
            self.top.set(scene.travel);
        }
        scene
    }

    /// The rows that the user has scrolled, and the rows that the user can scroll.
    fn view(&self, size: Size) -> (i32, i32) {
        let scene = self.scene(size);
        (scene.scrolled, scene.travel)
    }

    /// Selects a peer, and scrolls until its card is in the window.
    fn select(&self, size: Size, peer: usize) {
        self.set_selected(Some(peer));
        let scene = self.scene(size);
        let Some(card) = scene.layout.cards.iter().find(|card| card.peer == peer) else {
            return;
        };
        let rest = scene.offset - scene.scrolled;
        let last = card.top + card.height - graph_window(size, scene.full).1 - rest;
        let top = scene.scrolled.max(last).min(card.top - rest);
        self.top.set(top.clamp(0, scene.travel));
    }

    /// Goes to the next card on the screen, or to the one before it.
    fn select_next(&self, size: Size, is_back: bool) {
        let scene = self.scene(size);
        let cards = &scene.layout.cards;
        let at = cards
            .iter()
            .position(|card| Some(card.peer) == scene.selected);
        let next = match (at, is_back) {
            (None, false) => 0,
            (None, true) => cards.len() - 1,
            (Some(at), false) => (at + 1) % cards.len(),
            (Some(at), true) => (at + cards.len() - 1) % cards.len(),
        };
        self.select(size, cards[next].peer);
    }

    fn set_selected(&self, peer: Option<usize>) {
        let topology = self.topology.peek();
        let key = peer.map(|peer| topology.peers[peer].key.clone());
        self.selected.set(key);
    }

    fn show_full(&self, full: Option<Kind>) {
        self.full.set(full);
        self.skipped.set(0);
    }

    /// On a title, the box fills the window, or goes back. On a card, the peer is selected. On no
    /// card, the selection ends.
    fn click(&self, size: Size, mouse: MouseEvent) {
        let scene = self.scene(size);
        let place = (i32::from(mouse.column), i32::from(mouse.row));
        if let Some(kind) = scene.title_at(size, place) {
            let is_back = scene.full.is_some();
            return self.show_full((!is_back).then_some(kind));
        }
        if scene.full.is_some_and(|kind| kind != Kind::Topology) {
            return;
        }
        let (columns, rows) = window(size, scene.full);
        // The border and the padding.
        let column = i32::from(mouse.column) - 1 - i32::from(BOX_PADDING.left);
        let row = i32::from(mouse.row) - 1 - i32::from(BOX_PADDING.top);
        // A card can end at the right edge, and the column beside it is still its pane's.
        if !(0..=columns).contains(&column) || !(0..rows).contains(&row) {
            return;
        }
        let cell = (column, row + scene.offset);
        let card = scene.card_at(cell);
        match scene
            .card_for_pane(cell)
            .and_then(|found| scene.topology.peers[found.peer].open_pane())
        {
            Some(pane) => self.open_pane(pane),
            None => self.set_selected(card.map(|card| card.peer)),
        }
    }

    fn scroll(&self, size: Size, rows: i32) {
        let scene = self.scene(size);
        if let Some(hidden) = scene.hidden_entries(size) {
            // The log starts at its end.
            let is_log = scene.full == Some(Kind::Log);
            let rows = if is_log { -rows } else { rows };
            let skipped = scene.skipped.clamp(0, hidden);
            self.skipped.set((skipped + rows).clamp(0, hidden));
            return;
        }
        let (top, travel) = self.view(size);
        self.top.set((top + rows).clamp(0, travel));
    }

    /// The row under the pointer at the press stays under it. A finger moves by a cell when it
    /// taps, so this much is still a click, on the cell of the press.
    fn drag(&self, size: Size, mouse: MouseEvent) {
        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            let (scrolled, travel) = self.view(size);
            let row = scrolled + i32::from(mouse.row);
            // A phone has no key: a tap takes the notice away too.
            self.notice.set(None);
            self.held.set(Some(Press { mouse, row, travel }));
            self.dragged.set(false);
        } else if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
            let Some(press) = self.held.peek() else {
                return;
            };
            if press.mouse.column.abs_diff(mouse.column) > 1
                || press.mouse.row.abs_diff(mouse.row) > 1
            {
                self.dragged.set(true);
            }
            let is_graph = self.full.peek().is_none_or(|kind| kind == Kind::Topology);
            if self.dragged.peek() && is_graph {
                let top = press.row - i32::from(mouse.row);
                self.top.set(top.clamp(0, press.travel));
            }
        } else if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
            let press = self.held.peek();
            self.held.set(None);
            if let Some(press) = press.filter(|_| !self.dragged.peek()) {
                self.click(size, press.mouse);
            }
        }
    }
}

fn on_event(shown: &Shown, event: &Event, size: Size) -> ControlFlow<()> {
    if let Event::Key(key) = event {
        if key.kind == KeyEventKind::Release {
            return ControlFlow::Continue(());
        }
        shown.notice.set(None);
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let is_back = matches!(key.code, KeyCode::Char('q') | KeyCode::Esc);
        if is_back && shown.full.peek().is_some() {
            shown.show_full(None);
            return ControlFlow::Continue(());
        }
        if key.code == KeyCode::Esc && shown.selected.peek().is_some() {
            shown.selected.set(None);
            return ControlFlow::Continue(());
        }
        if is_back || (control && key.code == KeyCode::Char('c')) {
            return ControlFlow::Break(());
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            shown.select_next(size, key.code == KeyCode::BackTab);
        } else if key.code == KeyCode::Char('o') {
            shown.open_selected_pane();
        } else if key.code == KeyCode::Char('m') {
            shown.switch();
        } else if let Some(rows) = key_scroll(key.code, window(size, shown.full.peek()).1) {
            shown.scroll(size, rows);
        }
    } else if let Event::Mouse(mouse) = event {
        shown.drag(size, *mouse);
        if mouse.kind == MouseEventKind::ScrollUp {
            shown.scroll(size, -SCROLL);
        } else if mouse.kind == MouseEventKind::ScrollDown {
            shown.scroll(size, SCROLL);
        }
    }
    ControlFlow::Continue(())
}

/// The rows that a key scrolls.
fn key_scroll(code: KeyCode, height: i32) -> Option<i32> {
    let page = (height - SCROLL).max(1);
    let keys = [
        (KeyCode::Down, 'j', SCROLL),
        (KeyCode::Up, 'k', -SCROLL),
        (KeyCode::PageDown, ' ', page),
        (KeyCode::PageUp, 'b', -page),
        (KeyCode::Home, 'g', -i32::from(u16::MAX)),
        (KeyCode::End, 'G', i32::from(u16::MAX)),
    ];
    keys.into_iter()
        .find(|(key, letter, _)| code == *key || code == KeyCode::Char(*letter))
        .map(|(_, _, rows)| rows)
}

/// The columns and rows for the graph in the topology box, as the flexbox of [`Scene::view`] gives
/// them.
fn window((width, height): Size, full: Option<Kind>) -> Size {
    let panels = match full {
        Some(_) => 0,
        None if width >= WIDE => 1,
        None => 2,
    };
    let taken = 1 + panels * i32::from(PANEL) + 2 + i32::from(BOX_PADDING.top);
    let sides = 2 + i32::from(BOX_PADDING.left + BOX_PADDING.right);
    ((width - sides).max(0), (height - taken).max(0))
}

/// The window of the graph. A list that fills the window leaves it as it is among the boxes, where
/// it shows again.
fn graph_window(size: Size, full: Option<Kind>) -> Size {
    window(size, full.filter(|kind| *kind == Kind::Topology))
}

/// The columns of the two boxes that are side by side: the tasks and the log. The layout shares
/// the row between them, and this asks it what each one gets.
fn side_by_side(width: i32) -> [i32; 2] {
    layout::shares(width, HALVES)
}

/// What the user chose to look at.
#[derive(Debug, Clone, Default)]
struct Viewpoint {
    top: i32,
    selected: Option<String>,
    full: Option<Kind>,
    skipped: i32,
    switches: bool,
    notice: Option<&'static str>,
}

/// One state of the gossip, and where all of it goes in a window.
struct Scene {
    topology: Rc<Topology>,
    layout: Layout,
    /// The peer that the user looks at, if it is still there.
    selected: Option<usize>,
    /// The names on the lines of the selected peer. To place them is the costly part of a frame.
    names: Vec<(usize, Label)>,
    full: Option<Kind>,
    skipped: i32,
    /// Whether the source has another gossip.
    switches: bool,
    notice: Option<&'static str>,
    /// The row of the graph that is the first in the window. It is negative where the window has
    /// free rows over the graph.
    offset: i32,
    /// The rows that the user has scrolled, from where the graph is with no scroll.
    scrolled: i32,
    /// The rows that the user can scroll.
    travel: i32,
}

impl Scene {
    fn card_at(&self, (column, row): Point) -> Option<&Card> {
        self.layout.cards.iter().find(|card| {
            (card.left..card.left + card.width).contains(&column)
                && (card.top..card.top + card.height).contains(&row)
        })
    }

    /// The card whose pane a tap on `cell` means. A card that holds the cell has it for itself.
    fn card_for_pane(&self, cell: Point) -> Option<&Card> {
        match self.card_at(cell) {
            Some(card) => Some(card).filter(|card| card.is_pane_corner(cell)),
            None => self.card_beside(cell),
        }
    }

    /// The card whose pane a tap just outside it means: none where the name of a line is.
    fn card_beside(&self, (column, row): Point) -> Option<&Card> {
        let is_named = self.names.iter().any(|(at, label)| {
            let link = &self.topology.links[self.layout.routes[*at].link];
            label_columns(link, label).contains(&column) && label_rows(link, label).contains(&row)
        });
        let mut cards = self.layout.cards.iter();
        cards
            .find(|card| card.is_near_pane_corner((column, row)))
            .filter(|_| !is_named)
    }

    fn new(
        topology: Rc<Topology>,
        view: Viewpoint,
        size: Size,
        placement: &mut Option<Placement>,
    ) -> Self {
        let (width, height) = graph_window(size, view.full);
        let layout = Layout::placed(placement, &topology, width);
        let selected = view.selected.and_then(|key| {
            let mut peers = topology.peers.iter();
            peers.position(|peer| peer.key == key)
        });
        // A graph that fits is in the middle. Only the nodes and the size decide where a card is:
        // what is drawn only says how far the user can scroll.
        let rest = ((layout.reserved - height) / 2).min(0);
        let names = graph::names(&topology, &layout, selected);
        let travel = (graph::rows(&topology, &layout, &names) - height - rest).max(0);
        // The hint, or the note on the links not drawn, can go 1 row past the channels.
        let most = (layout.reserved + 1 - height - rest).max(0);
        let scrolled = view.top.clamp(0, most);
        Self {
            switches: view.switches,
            notice: view.notice,
            offset: rest + scrolled,
            scrolled,
            travel,
            selected,
            names,
            full: view.full,
            skipped: view.skipped,
            topology,
            layout,
        }
    }

    /// The room of a list that fills the window: all but its border, its padding and the footer.
    fn full_room(&self, (width, height): Size) -> Room {
        Room {
            columns: width,
            rows: Some((height - 3 - i32::from(BOX_PADDING.top)).max(0)),
            offset: self.skipped,
        }
    }

    /// The entries that do not fit in the list that fills the window, when a list does.
    fn hidden_entries(&self, size: Size) -> Option<i32> {
        let count = match self.full? {
            Kind::Topology => return None,
            Kind::Tasks => tasks_of(&self.topology, self.selected).len(),
            Kind::Log => events_of(&self.topology, self.selected).len(),
        };
        Some(self.full_room(size).hidden(count))
    }

    /// The box whose title is at this column and row.
    fn title_at(&self, (width, height): Size, (column, row): (i32, i32)) -> Option<Kind> {
        let panel = i32::from(PANEL);
        let [first, _] = side_by_side(width);
        let log = (height - 1 - panel, if width >= WIDE { first } else { 0 });
        let tasks = if width >= WIDE { log.0 } else { log.0 - panel };
        let places = [
            (Kind::Topology, (0, 0)),
            (Kind::Tasks, (tasks, 0)),
            (Kind::Log, log),
        ];
        let mut shown = places
            .into_iter()
            .filter_map(|(kind, place)| match self.full {
                Some(full) => (full == kind).then_some((kind, (0, 0))),
                None => Some((kind, place)),
            });
        let found = shown.find(|(kind, (top, left))| {
            let title = match kind {
                Kind::Topology => gossip_pill(&self.topology, self.selected, width),
                Kind::Tasks => tasks_title(&self.topology, self.selected, self.full.is_some()),
                Kind::Log => log_title(&self.topology, self.selected, self.full.is_some()),
            };
            let cells = i32::try_from(title.width()).unwrap_or(0);
            // A title starts after two columns of the border.
            row == *top && (left + 2..left + 2 + cells).contains(&column)
        });
        found.map(|(kind, _)| kind)
    }

    fn view(&self, size: Size, tick: i32) -> View {
        let topology = &self.topology;
        let boxes = match self.full {
            None => self.boxes(size.0, tick),
            Some(Kind::Topology) => vec![self.graph(size.0)],
            Some(Kind::Tasks) => {
                vec![tasks(topology, self.selected, self.full_room(size), tick)]
            }
            Some(Kind::Log) => vec![log(topology, self.selected, self.full_room(size))],
        };
        let hidden = self
            .hidden_entries(size)
            .unwrap_or_else(|| self.travel.max(self.scrolled));
        let is_full = self.full.is_some();
        let selected = match self.selected {
            None => Selected::Nothing,
            Some(peer) if topology.peers[peer].open_pane().is_some() => Selected::PeerWithPane,
            Some(_) => Selected::Peer,
        };
        flexible(vec![
            // Its own box, so that in a low window it is cut and the footer is not.
            flexible(boxes),
            footer(
                selected,
                &Footer {
                    switches: self.switches,
                    columns: size.0,
                    can_scroll: hidden > 0,
                    is_full,
                    notice: self.notice,
                },
            ),
        ])
    }

    fn graph(&self, width: i32) -> View {
        let props = DivProps {
            flex_grow: 1,
            scroll: (0, self.offset),
            ..DivProps::default()
        };
        let graph = View::div(
            props,
            graph::canvas(&self.topology, &self.layout, (self.selected, &self.names)),
        );
        let title = gossip_pill(&self.topology, self.selected, width);
        panel(&title, None, BOX_PADDING, vec![graph])
    }

    /// The topology, and below it the tasks and the log.
    fn boxes(&self, width: i32, tick: i32) -> Vec<View> {
        let [left, right] = if width >= WIDE {
            side_by_side(width)
        } else {
            [width, width]
        };
        let room = Room {
            columns: left,
            rows: None,
            offset: 0,
        };
        let tasks = tasks(&self.topology, self.selected, room, tick);
        let room = Room {
            columns: right,
            ..room
        };
        let log = log(&self.topology, self.selected, room);
        let graph = self.graph(width);
        if width >= WIDE {
            vec![graph, row(0, vec![half(tasks), half(log)])]
        } else {
            vec![graph, tasks, log]
        }
    }
}

fn screen(shown: Shown, size: Signal<Size>) -> ComponentBox {
    Box::pin(
        #[coroutine]
        static move || {
            loop {
                let topology = shown.topology.get();
                let switches = shown.source.borrow().switches();
                let notice = shown.notice.get();
                let view = Viewpoint {
                    top: shown.top.get(),
                    selected: shown.selected.get(),
                    full: shown.full.get(),
                    skipped: shown.skipped.get(),
                    switches,
                    notice,
                };
                let scene = shown.drawn_scene(topology, view, size.get());
                yield Step::View(scene.view(size.get(), shown.tick.get()));
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet};
    use std::ops::ControlFlow;
    use std::rc::Rc;

    use visage_tui::runtime::{Runtime, render_frame};
    use visage_tui::terminal::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind, Size,
    };
    use visage_tui::tui::layout_state::LayoutState;
    use visage_tui::tui::screen_buffer::ScreenBuffer;
    use visage_tui::tui::width;
    use visage_tui::{Signal, Step};

    use super::{
        BOX_PADDING, Kind, PANEL, Scene, Shown, Viewpoint, WIDE, on_event, screen, window,
    };
    use crate::graph::{CHAT, PEER};
    use crate::layout::{Card, Label, Layout, Route, label_columns, label_rows};
    use crate::mock::{self, Mock};
    use crate::pane::Pane;
    use crate::panels::{state_text, tasks_of};
    use crate::source::Source;
    use crate::topology::{Computer, Event as LogEvent, Link, Path, Place, Topology};

    /// The screen of the mock at `step` of its story, with its first gossip.
    fn shown_at(step: i32) -> Shown {
        Shown::new(mock::at(step, mock::SIZES[0]), Mock::default())
    }

    fn set_story(shown: &Shown, step: i32, peers: usize) {
        shown.topology.set(Rc::new(mock::at(step, peers)));
    }

    fn selected_peer(shown: &Shown) -> Option<usize> {
        shown.scene((80, 40)).selected
    }

    fn rows(step: i32, peers: usize, size: Size) -> Vec<String> {
        let shown = shown_at(step);
        set_story(&shown, step, peers);
        frame(&shown, size)
    }

    fn frame(shown: &Shown, size: Size) -> Vec<String> {
        let buffer = paint(shown, size);
        let width = usize::try_from(size.0).expect("a test screen has a small width");
        let rows = buffer.chars.chunks(width);
        let rows = rows.map(<[String]>::concat);
        rows.map(|row| row.trim_end().to_owned()).collect()
    }

    fn paint(shown: &Shown, size: Size) -> ScreenBuffer {
        let mut app = Runtime::terminal(screen(shown.clone(), Signal::new(size)));
        render_frame(&mut app, &mut LayoutState::new(), None, size).1
    }

    /// The rows of the graph in the frame, with no border.
    fn graph_rows(shown: &Shown, size: Size) -> Vec<String> {
        let first = 1 + usize::from(BOX_PADDING.top);
        let count = usize::try_from(window(size, None).1).expect("the window has rows");
        let rows = frame(shown, size).into_iter().skip(first).take(count);
        rows.map(|row| row.trim_matches(['│', ' ']).to_owned())
            .collect()
    }

    /// The last row of the drawing, as a window that holds all of it shows it.
    fn last_drawn(shown: &Shown, width: i32) -> String {
        let mut rows = graph_rows(shown, (width, 500)).into_iter();
        rows.rfind(|row| !row.is_empty())
            .expect("the graph draws something")
    }

    #[test]
    fn the_end_of_a_scroll_shows_the_last_row_of_the_graph() {
        let size = (80, 24);
        let (_, height) = window(size, None);
        // The last row of the graph in the window: the title and the padding are over the first.
        let last = usize::try_from(1 + height).expect("the window has rows");
        for peers in [3, 9] {
            let shown = shown_at(50);
            set_story(&shown, 50, peers);
            shown.scroll(size, i32::MAX / 2);
            let end = shown.view(size).0;
            let row = &frame(&shown, size)[last];
            assert!(
                row.chars().any(|cell| !" │".contains(cell)),
                "{peers} peers: {row:?}"
            );
            shown.scroll(size, -super::SCROLL);
            assert_eq!(shown.view(size).0, end - super::SCROLL, "{peers} peers");

            // A name can reach under the last line, and the scroll reaches its end.
            for peer in 0..peers {
                shown.set_selected(Some(peer));
                shown.scroll(size, i32::MAX / 2);
                let bottom = graph_rows(&shown, size).pop();
                let drawn = last_drawn(&shown, size.0);
                assert_eq!(bottom, Some(drawn), "{peers} peers, {peer}");
            }
        }
    }

    /// The screen row of each card, by its peer.
    fn card_screen_rows(shown: &Shown, size: Size) -> BTreeMap<usize, i32> {
        let scene = shown.scene(size);
        let cards = scene.layout.cards.iter();
        cards
            .map(|card| (card.peer, card.top - scene.offset))
            .collect()
    }

    /// The gossip as it is, and with each change of its links.
    fn link_changes(all: &Topology) -> Vec<Topology> {
        let mut changes = vec![all.clone()];
        for lost in 0..all.links.len() {
            let mut one_less = all.clone();
            one_less.links.remove(lost);
            changes.push(one_less);
        }
        let mut none = all.clone();
        none.links.clear();
        changes.push(none);
        changes.push(all.clone());
        changes
    }

    /// With each change of the links, with no peer and with each one selected, every card is on
    /// its row of `still`.
    fn assert_cards_stay(shown: &Shown, size: Size, still: &BTreeMap<usize, i32>, all: &Topology) {
        for (change, changed) in link_changes(all).into_iter().enumerate() {
            put(shown, changed);
            for selected in std::iter::once(None).chain((0..still.len()).map(Some)) {
                shown.set_selected(selected);
                assert_eq!(
                    card_screen_rows(shown, size),
                    *still,
                    "{size:?}, change {change}, {selected:?}"
                );
            }
        }
    }

    #[test]
    fn no_link_and_no_selection_moves_a_card_on_the_screen() {
        for (peers, width) in (1..=9).flat_map(|peers| [(peers, 80), (peers, 160)]) {
            let shown = shown_at(50);
            let all = mock::at(50, peers);
            set_story(&shown, 50, peers);
            let tall = (width, 500);
            let reserved = shown.scene(tall).layout.reserved;
            let taken = tall.1 - window(tall, None).1;
            for free in [-3, -1, 0, 1, 2, 3, 5, 9] {
                let size = (width, reserved + taken + free);
                put(&shown, all.clone());
                shown.set_selected(None);
                let still = card_screen_rows(&shown, size);
                assert_cards_stay(&shown, size, &still, &all);
                // In a window that holds the graph, a scroll still reaches the end of a name.
                put(&shown, all.clone());
                shown.set_selected(peers.checked_sub(1));
                shown.scroll(size, i32::MAX / 2);
                let drawn = last_drawn(&shown, width);
                let rows = graph_rows(&shown, size);
                assert!(rows.contains(&drawn), "{peers} peers, {size:?}: {rows:?}");
                shown.top.set(0);
            }
        }
    }

    /// `all`, and `all` where every second agent only looks.
    fn with_observers(all: Topology) -> [Topology; 2] {
        let mut watched = all.clone();
        for peer in watched.peers.iter_mut().skip(1).step_by(2) {
            peer.is_observer = true;
        }
        [all, watched]
    }

    /// The orders in which `count` links come: as listed, the other way round, and every second
    /// one before the others.
    fn link_orders(count: usize) -> [Vec<usize>; 3] {
        let listed: Vec<usize> = (0..count).collect();
        let reversed = listed.iter().rev().copied().collect();
        let (even, odd): (Vec<usize>, Vec<usize>) = listed.iter().partition(|link| *link % 2 == 0);
        let split = [odd, even].concat();
        [listed, reversed, split]
    }

    /// A screen that opens on `all` with the links in `here` only, and then gets the others one
    /// by one in `order`. No card leaves its row.
    fn assert_links_come_still(all: &Topology, here: &[usize], order: &[usize], size: Size) {
        let with = |links: &[usize]| {
            let mut topology = all.clone();
            topology.links = links.iter().map(|link| all.links[*link]).collect();
            topology
        };
        let mut here = here.to_vec();
        let shown = Shown::new(with(&here), Mock::default());
        let still = card_screen_rows(&shown, size);
        for link in order {
            if !here.contains(link) {
                here.push(*link);
                put(&shown, with(&here));
                let now = card_screen_rows(&shown, size);
                assert_eq!(now, still, "{size:?}, {here:?}");
            }
        }
    }

    /// The first screen has no link, or all links but one.
    fn assert_no_first_link_moves_a_card(all: &Topology, width: i32) {
        let listed: Vec<usize> = (0..all.links.len()).collect();
        let shown = Shown::new(all.clone(), Mock::default());
        let reserved = shown.scene((width, 500)).layout.reserved;
        let taken = 500 - window((width, 500), None).1;
        for free in [-1, 4] {
            let size = (width, reserved + taken + free);
            for order in link_orders(listed.len()) {
                assert_links_come_still(all, &[], &order, size);
            }
            for lost in &listed {
                let mut here = listed.clone();
                here.retain(|link| link != lost);
                assert_links_come_still(all, &here, &listed, size);
            }
        }
    }

    #[test]
    fn a_link_that_comes_for_the_first_time_moves_no_card() {
        let gossips = (1..=9).flat_map(|peers| with_observers(mock::at(50, peers)));
        for all in gossips {
            for width in [80, 160] {
                assert_no_first_link_moves_a_card(&all, width);
            }
        }
    }

    /// The row and the column of each nickname that the frame of the graph shows.
    fn nicknames(shown: &Shown, size: Size) -> Vec<(usize, usize, String)> {
        let first = 1 + usize::from(BOX_PADDING.top);
        let count = usize::try_from(window(size, None).1).expect("the window has rows");
        let rows = frame(shown, size).into_iter().enumerate();
        let mut found = Vec::new();
        for (row, line) in rows.skip(first).take(count) {
            let starts = line.match_indices('<');
            found.extend(starts.map(|(at, _)| {
                let column = line[..at].chars().count();
                let name = line[at..].split('>').next().unwrap_or_default();
                (row, column, name.to_owned())
            }));
        }
        found
    }

    /// A change of the gossip or of the view that brings and takes no node.
    type Change = fn(&Shown, &Topology, Size);

    fn changed(shown: &Shown, all: &Topology, change: fn(&mut Topology)) {
        let mut topology = all.clone();
        change(&mut topology);
        put(shown, topology);
    }

    fn esc(shown: &Shown, size: Size) {
        let key = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let flow = on_event(shown, &key, size);
        assert_eq!(flow, ControlFlow::Continue(()), "the screen is still there");
    }

    const CHANGES: [(&str, Change); 7] = [
        ("the names go", |shown, _, size| esc(shown, size)),
        ("the links end", |shown, all, _| {
            changed(shown, all, |topology| topology.links.clear());
        }),
        ("the last link ends", |shown, all, _| {
            changed(shown, all, |topology| {
                topology.links.truncate(topology.links.len() - 1);
            });
        }),
        ("the tasks end", |shown, all, _| {
            changed(shown, all, |topology| topology.tasks.clear());
        }),
        ("a place is not known", |shown, all, _| {
            changed(shown, all, |topology| {
                topology.links.iter_mut().for_each(|link| link.place = None);
            });
        }),
        ("a path changes", |shown, all, _| {
            changed(shown, all, |topology| {
                let links = topology.links.iter_mut();
                links.for_each(|link| link.path = Path::Multihop);
            });
        }),
        (
            "the graph fills the window and goes back",
            |shown, _, size| {
                shown.show_full(Some(Kind::Topology));
                frame(shown, size);
                shown.show_full(None);
            },
        ),
    ];

    /// At the end of a scroll, with `peer` selected, no change moves a nickname.
    fn assert_the_end_stays(all: &Topology, peer: usize, size: Size) -> usize {
        let mut seen = 0;
        for (what, change) in CHANGES {
            let shown = Shown::new(all.clone(), Mock::default());
            shown.set_selected(Some(peer));
            shown.scroll(size, i32::MAX / 2);
            let still = nicknames(&shown, size);
            seen += still.len();
            change(&shown, all, size);
            assert_eq!(nicknames(&shown, size), still, "{what}, {peer}, {size:?}");
            // And back, as with a link that flaps.
            put(&shown, all.clone());
            assert_eq!(nicknames(&shown, size), still, "{what} and back, {peer}");
        }
        seen
    }

    /// [`assert_the_end_stays`] with each peer selected, and the nicknames that it saw.
    fn assert_each_end_stays(all: &Topology, size: Size) -> usize {
        let peers = 0..all.peers.len();
        peers
            .map(|peer| assert_the_end_stays(all, peer, size))
            .sum()
    }

    #[test]
    fn no_change_moves_a_card_at_the_end_of_a_scroll() {
        let mut seen = 0;
        for peers in [2, 3, 5, 9] {
            let all = mock::at(50, peers);
            for size in [(80, 24), (80, 33), (80, 40), (160, 24), (160, 40)] {
                seen += assert_each_end_stays(&all, size);
            }
        }
        assert!(seen > 0, "no end has a nickname to look at: {seen}");
    }

    /// The empty rows that a node leaves behind may stay until the user scrolls.
    #[test]
    fn a_node_that_leaves_or_a_new_size_brings_the_scroll_back_to_the_drawing() {
        let size = (80, 24);
        for peers in [5, 3, 2, 1] {
            let shown = shown_at(50);
            set_story(&shown, 50, 9);
            shown.scroll(size, i32::MAX / 2);
            frame(&shown, size);
            set_story(&shown, 50, peers);
            let bottom = graph_rows(&shown, size).pop();
            let drawn = last_drawn(&shown, size.0);
            assert_eq!(bottom, Some(drawn), "{peers} peers, no key pressed");
        }
        for height in [26, 33, 50, 70] {
            let shown = shown_at(50);
            shown.scroll(size, i32::MAX / 2);
            frame(&shown, size);
            let drawn = last_drawn(&shown, size.0);
            let rows = graph_rows(&shown, (size.0, height));
            assert!(rows.contains(&drawn), "height {height}: {rows:?}");
            let written = shown.top.peek();
            let scrolled = shown.view((size.0, height)).0;
            assert_eq!(
                written, scrolled,
                "height {height}: the scroll is written back"
            );
        }
    }

    #[test]
    fn a_scroll_after_a_node_leaves_shows_the_graph_at_once() {
        let size = (80, 24);
        let shown = shown_at(50);
        set_story(&shown, 50, 9);
        shown.scroll(size, i32::MAX / 2);
        for peers in [5, 3, 2, 1] {
            set_story(&shown, 50, peers);
            shown.scroll(size, -super::SCROLL);
            let rows = graph_rows(&shown, size);
            assert!(rows.iter().any(|row| !row.is_empty()), "{peers}: {rows:?}");
        }
    }

    #[test]
    fn a_card_that_tab_selects_under_a_full_list_is_in_the_window_of_the_graph() {
        let size = (80, 40);
        let (_, height) = window(size, None);
        for kind in [Kind::Tasks, Kind::Log] {
            let shown = shown_at(50);
            shown.show_full(Some(kind));
            for _ in 0..9 {
                shown.select_next(size, false);
                shown.show_full(None);
                let scene = shown.scene(size);
                let card = scene.layout.cards.iter();
                let card = card
                    .filter(|card| Some(card.peer) == scene.selected)
                    .map(|card| (card.top - scene.offset, card.height))
                    .next();
                let (top, rows) = card.expect("a selection outlives the list that hid its card");
                assert!(
                    top >= 0 && top + rows <= height,
                    "{kind:?}: {top}+{rows} in {height}"
                );
                shown.show_full(Some(kind));
            }
        }
    }

    /// `cargo test -p agent-gossip-dash print -- --ignored --nocapture`
    #[test]
    #[ignore = "prints the screens for a person to look at"]
    fn print_the_screens() {
        for (peers, size) in [
            (9, (150, 60)),
            (9, (90, 75)),
            (9, (44, 110)),
            (20, (150, 110)),
        ] {
            println!("== {peers} peers, {size:?}");
            println!("{}", rows(50, peers, size).join("\n"));
        }
    }

    /// The layout of each gossip of the mock at each of `widths`.
    fn layouts(widths: &[i32]) -> impl Iterator<Item = (usize, i32, Topology, Layout)> {
        let sizes = mock::SIZES.into_iter();
        let all = sizes.flat_map(|peers| widths.iter().map(move |width| (peers, *width)));
        all.map(|(peers, width)| {
            let topology = mock::at(50, peers);
            let layout = Layout::new(&topology, width);
            (peers, width, topology, layout)
        })
    }

    #[test]
    fn every_width_shows_every_peer_and_no_card_leaves_the_window() {
        for (peers, width, topology, layout) in layouts(&[36, 44, 60, 80, 120, 200, 300]) {
            assert_eq!(layout.cards.len(), peers, "a card for each peer at {width}");
            for card in &layout.cards {
                assert!(
                    card.left >= 0 && card.left + card.width <= width,
                    "no horizontal scroll at {width}: {card:?}"
                );
            }
            assert_eq!(
                layout.routes.len() + layout.undrawn,
                topology.links.len(),
                "each link is drawn or counted at {width}"
            );
        }
    }

    /// Lines of two nets may cross, but a corner or an end on another net reads as a link that
    /// does not exist.
    #[test]
    fn no_line_goes_through_a_card() {
        for (peers, width, _, layout) in layouts(&[36, 60, 80, 120, 200]) {
            let routes = layout.routes.iter();
            let pairs = routes.flat_map(|route| {
                let pairs = route.points.windows(2);
                pairs.map(move |pair| (route, pair))
            });
            for (route, pair) in pairs {
                let (from, to) = (pair[0].min(pair[1]), pair[0].max(pair[1]));
                assert!(from.0 == to.0 || from.1 == to.1, "no diagonal: {route:?}");
                let hit = layout.cards.iter().find(|card| holds(card, (from, to)));
                assert!(hit.is_none(), "{peers} peers at {width}: {route:?} {hit:?}");
            }
        }
    }

    /// A part of the straight line from `from` to `to` is on `card`.
    fn holds(card: &Card, (from, to): ((i32, i32), (i32, i32))) -> bool {
        from.0 < card.left + card.width
            && to.0 >= card.left
            && from.1.min(to.1) < card.top + card.height
            && from.1.max(to.1) >= card.top
    }

    #[test]
    fn each_end_of_a_line_is_next_to_its_card() {
        for (_, width, _, layout) in layouts(&[36, 60, 80, 120, 200]) {
            for route in &layout.routes {
                assert!(
                    route.points.len() > 1,
                    "a link with no way on the screen: {route:?}"
                );
                let last = route.points[route.points.len() - 1];
                assert_touches(&layout, route, (route.ends.0, route.points[0]), width);
                assert_touches(&layout, route, (route.ends.1, last), width);
            }
        }
    }

    fn assert_touches(
        layout: &Layout,
        route: &Route,
        (peer, (column, row)): (usize, (i32, i32)),
        width: i32,
    ) {
        let mut cards = layout.cards.iter();
        let card = cards
            .find(|card| card.peer == peer)
            .expect("each peer has one");
        assert!(
            card.left < column && column < card.left + card.width - 1,
            "a line beside its card at {width}: {route:?} {card:?}"
        );
        assert!(
            row == card.top - 1 || row == card.top + card.height,
            "a line that touches no card at {width}: {route:?} {card:?}"
        );
    }

    /// The boxes of a selected `peer` are one for each of its links, whole in the window, and
    /// none lies on another box or a card.
    fn assert_boxes_of(topology: &Topology, layout: &Layout, (peer, width): (usize, i32)) {
        let links = topology.links.iter().enumerate().filter(|(_, link)| {
            let (one, two) = link.ends;
            one == peer || two == peer
        });
        let links: BTreeSet<usize> = links.map(|(index, _)| index).collect();
        let boxes = layout.boxes(topology, &links);
        let with_one = boxes.iter().map(|(at, _)| layout.routes[*at].link);
        let with_one: BTreeSet<usize> = with_one.collect();
        assert_eq!(with_one, links, "a box for each link of {peer} at {width}");
        let link = |at: usize| &topology.links[layout.routes[at].link];
        let columns = |at, label| label_columns(link(at), label);
        for (at, label) in &boxes {
            let own = columns(*at, label);
            assert!(
                own.start >= 0 && own.end <= width,
                "a box that the window cuts: {label:?}"
            );
            let rows = label_rows(link(*at), label);
            let rows = *rows.start()..rows.end() + 1;
            let card = layout.cards.iter().find(|card| {
                let is_level = card.top < rows.end && rows.start < card.top + card.height;
                is_level && card.left < own.end && own.start < card.left + card.width
            });
            assert!(card.is_none(), "{label:?} is on {card:?}");
            let other = boxes.iter().find(|(other, theirs)| {
                let theirs_columns = columns(*other, theirs);
                let their_rows = label_rows(link(*other), theirs);
                let is_level = *their_rows.start() < rows.end && rows.start <= *their_rows.end();
                other != at
                    && is_level
                    && theirs_columns.start < own.end
                    && own.start < theirs_columns.end
            });
            assert!(other.is_none(), "a box on a box: {label:?} {other:?}");
        }
    }

    fn assert_boxes_of_each_peer(topology: &Topology, width: i32) {
        let layout = Layout::new(topology, width);
        for peer in 0..topology.peers.len() {
            assert_boxes_of(topology, &layout, (peer, width));
        }
    }

    #[test]
    fn each_link_of_a_selected_peer_of_the_mock_has_a_box() {
        for size in [3, 9, 20] {
            let topology = mock::at(60, size);
            for width in [60, 80, 120] {
                assert_boxes_of_each_peer(&topology, width);
            }
        }
    }

    #[test]
    fn each_link_of_a_selected_peer_of_a_full_mesh_has_a_box() {
        let paths = [Path::Udp, Path::Relay, Path::Multihop, Path::Webrtc];
        for size in 2..=9 {
            let mesh = full_mesh(size, false, &paths);
            for width in [60, 80, 120] {
                assert_boxes_of_each_peer(&mesh, width);
            }
        }
    }

    #[test]
    fn a_box_with_room_has_its_line_in_the_middle() {
        let mesh = full_mesh(2, false, &[Path::Relay]);
        for width in [60, 80, 120] {
            let layout = Layout::new(&mesh, width);
            let boxes = layout.boxes(&mesh, &BTreeSet::from([0]));
            let label = boxes[0].1;
            let columns = label_columns(&mesh.links[layout.routes[boxes[0].0].link], &label);
            assert_eq!(
                label.column,
                i32::midpoint(columns.start, columns.end),
                "a line at a side of its box reads as passing it at {width}"
            );
        }
    }

    /// The character of each cell that `routes` go through, with the arms of them all.
    fn line_chars<'route>(
        routes: impl Iterator<Item = &'route Route>,
    ) -> BTreeMap<(i32, i32), &'static str> {
        let mut arms: BTreeMap<(i32, i32), [bool; 4]> = BTreeMap::new();
        for pair in routes.flat_map(|route| route.points.windows(2)) {
            let (low, high) = (pair[0].min(pair[1]), pair[0].max(pair[1]));
            let cells =
                (low.0..=high.0).flat_map(|column| (low.1..=high.1).map(move |row| (column, row)));
            for (column, row) in cells {
                let [up, down, left, right] = arms.entry((column, row)).or_default();
                *up |= row > low.1;
                *down |= row < high.1;
                *left |= column > low.0;
                *right |= column < high.0;
            }
        }
        arms.into_iter()
            .map(|(cell, arms)| (cell, joint_char(arms)))
            .collect()
    }

    fn joint_char([up, down, left, right]: [bool; 4]) -> &'static str {
        match (up, down, left, right) {
            (true, true, true, true) => "┼",
            (true, true, true, false) => "┤",
            (true, true, false, true) => "├",
            (true, false, true, true) => "┴",
            (false, true, true, true) => "┬",
            (true, false, true, false) => "╯",
            (true, false, false, true) => "╰",
            (false, true, true, false) => "╮",
            (false, true, false, true) => "╭",
            (_, _, false, false) => "│",
            (false, false, _, _) => "─",
        }
    }

    /// Each cell of a line that no card and no box covers shows the arms of the lines of the
    /// selected peer alone when one of them goes through it, and else those of all its lines.
    fn assert_joins_of_the_selection(topology: &Topology, selected: Option<usize>) {
        let size = (120, 200);
        let shown = shown_at(60);
        put(&shown, topology.clone());
        shown.set_selected(selected);
        let buffer = paint(&shown, size);
        let scene = shown.scene(size);
        let is_lit = |link: usize| {
            let (one, two) = scene.topology.links[link].ends;
            selected.is_some_and(|peer| one == peer || two == peer)
        };
        let lit: BTreeSet<usize> = (0..scene.topology.links.len())
            .filter(|link| is_lit(*link))
            .collect();
        let boxes = scene.layout.boxes(&scene.topology, &lit);
        let is_covered = |(column, row): (i32, i32)| {
            let on_card = scene.layout.cards.iter().any(|card| {
                (card.left..card.left + card.width).contains(&column)
                    && (card.top..card.top + card.height).contains(&row)
            });
            on_card
                || boxes.iter().any(|(at, label)| {
                    let link = &scene.topology.links[scene.layout.routes[*at].link];
                    label_columns(link, label).contains(&column)
                        && label_rows(link, label).contains(&row)
                })
        };
        let routes = &scene.layout.routes;
        let mut expected = line_chars(routes.iter());
        expected.extend(line_chars(routes.iter().filter(|route| is_lit(route.link))));
        for ((column, row), wanted) in expected {
            if is_covered((column, row)) {
                continue;
            }
            let at = (row - scene.offset + 2) * size.0 + column + 2;
            let shown_char = &buffer.chars[usize::try_from(at).expect("a cell")];
            // A dot of a flow stands in place of the line.
            assert!(
                shown_char == wanted || shown_char == "•",
                "{shown_char} for {wanted} at {column},{row} with {selected:?} selected"
            );
        }
    }

    #[test]
    fn a_line_of_the_selected_peer_has_no_stub_to_a_line_of_another() {
        let paths = [Path::Udp, Path::Relay, Path::Multihop, Path::Webrtc];
        let meshes = (2..=9).map(|size| full_mesh(size, false, &paths));
        for topology in meshes.chain([mock::at(60, 9)]) {
            let peers = (0..topology.peers.len()).map(Some);
            for selected in peers.chain([None]) {
                assert_joins_of_the_selection(&topology, selected);
            }
        }
    }

    /// The links of `peer` whose box lies on a cell of the line of another one of them.
    fn boxes_on_lit_lines(
        topology: &Topology,
        layout: &Layout,
        peer: usize,
    ) -> Vec<(usize, usize)> {
        let links = topology.links.iter().enumerate().filter(|(_, link)| {
            let (one, two) = link.ends;
            one == peer || two == peer
        });
        let links: BTreeSet<usize> = links.map(|(index, _)| index).collect();
        let lit = layout
            .routes
            .iter()
            .filter(|route| links.contains(&route.link));
        let lit: Vec<&Route> = lit.collect();
        let boxes = layout.boxes(topology, &links).into_iter();
        let on_one = boxes.filter(|(at, label)| {
            let own = &layout.routes[*at];
            let columns = label_columns(&topology.links[own.link], label);
            let rows = label_rows(&topology.links[own.link], label);
            let is_on = |route: &&Route| rows.clone().any(|row| route.covers(&columns, row));
            lit.iter()
                .any(|route| route.link != own.link && is_on(route))
        });
        let on_one = on_one.map(|(at, _)| {
            assert!(
                !layout.has_place_off_named_lines(topology, &links, at),
                "a box hides a line though it had another place: peer {peer} route {at}"
            );
            (peer, layout.routes[at].link)
        });
        on_one.collect()
    }

    /// The links with no place off the other lines of their peer, on any part of their line: in
    /// most, two sideways lines are a row apart, and a box is 3 rows.
    const NO_PLACE: [&str; 28] = [
        "mesh 4@120 peer 3 link 5",
        "mesh 4@80 peer 3 link 5",
        "mesh 5@120 peer 4 link 9",
        "mesh 6@120 peer 5 link 13",
        "mesh 6@60 peer 5 link 13",
        "mesh 6@60 peer 5 link 14",
        "mesh 6@80 peer 5 link 11",
        "mesh 7@80 peer 5 link 13",
        "mesh 7@80 peer 6 link 14",
        "mesh 7@80 peer 6 link 20",
        "mesh 8@120 peer 6 link 16",
        "mesh 8@120 peer 7 link 17",
        "mesh 8@120 peer 7 link 21",
        "mesh 8@120 peer 7 link 27",
        "mesh 8@60 peer 7 link 26",
        "mesh 8@60 peer 7 link 27",
        "mesh 8@80 peer 5 link 15",
        "mesh 9@120 peer 6 link 18",
        "mesh 9@120 peer 8 link 25",
        "mesh 9@120 peer 8 link 35",
        "mesh 9@60 peer 5 link 22",
        "mesh 9@60 peer 8 link 34",
        "mesh 9@80 peer 5 link 17",
        "mesh 9@80 peer 6 link 18",
        "mesh 9@80 peer 8 link 32",
        "mock 20@120 peer 4 link 7",
        "mock 9@120 peer 4 link 7",
        "mock 9@80 peer 1 link 4",
    ];

    #[test]
    fn a_box_lies_on_another_line_of_the_selected_peer_only_with_no_other_place() {
        let paths = [Path::Udp, Path::Relay, Path::Multihop, Path::Webrtc];
        let meshes = (2..=9).map(|size| (format!("mesh {size}"), full_mesh(size, false, &paths)));
        let mocks = [3, 9, 20].map(|size| (format!("mock {size}"), mock::at(60, size)));
        let mut found = Vec::new();
        for (name, topology) in meshes.chain(mocks) {
            found.extend(boxes_on_lit_lines_at_each_width(&name, &topology));
        }
        found.sort();
        assert_eq!(
            found, NO_PLACE,
            "a box newly hides a line, or one that did no more"
        );
    }

    fn boxes_on_lit_lines_at_each_width(name: &str, topology: &Topology) -> Vec<String> {
        let at_width = |width| {
            let layout = Layout::new(topology, width);
            let peers = 0..topology.peers.len();
            let found = peers.flat_map(|peer| boxes_on_lit_lines(topology, &layout, peer));
            let found = found.map(|(peer, link)| format!("{name}@{width} peer {peer} link {link}"));
            let found: Vec<String> = found.collect();
            found
        };
        [60, 80, 120].into_iter().flat_map(at_width).collect()
    }

    #[test]
    fn with_no_selection_no_line_has_a_box_and_a_selection_moves_nothing() {
        let size = (120, 200);
        let shown = shown_at(60);
        let plain = shown.scene(size).layout;
        let has_box = |buffer: &ScreenBuffer| buffer.chars.iter().any(|cell| cell == "\u{f0318}");
        assert!(
            !has_box(&paint(&shown, size)),
            "nothing tells which lines the user looks at"
        );
        shown.set_selected(Some(3));
        assert!(
            has_box(&paint(&shown, size)),
            "the types of the links of a peer were asked for"
        );
        let selected = shown.scene(size).layout;
        assert_eq!(selected.cards, plain.cards, "a selection moves no card");
        let points = |layout: &Layout| {
            let routes = layout.routes.iter().map(|route| route.points.clone());
            let points: Vec<_> = routes.collect();
            points
        };
        assert_eq!(
            points(&selected),
            points(&plain),
            "a box lies over the drawing"
        );
    }

    #[test]
    fn the_name_of_a_path_is_in_a_box_on_its_line_with_the_color_of_the_line() {
        let size = (120, 200);
        let shown = shown_at(60);
        for selected in [0, 3] {
            shown.set_selected(Some(selected));
            let buffer = paint(&shown, size);
            let scene = shown.scene(size);
            let links = scene.topology.links.iter().enumerate();
            let links =
                links.filter(|(_, link)| link.ends.0 == selected || link.ends.1 == selected);
            let links: BTreeSet<usize> = links.map(|(index, _)| index).collect();
            for (at, label) in scene.layout.boxes(&scene.topology, &links) {
                let route = &scene.layout.routes[at];
                assert_boxed(&buffer, (size.0, &scene), (route, label));
            }
        }
    }

    fn assert_boxed(
        buffer: &ScreenBuffer,
        (width, scene): (i32, &Scene),
        (route, label): (&Route, Label),
    ) {
        let (column, row) = (label.column, label.row);
        let cell = |across: i32, down: i32| {
            let at = (down - scene.offset + 2) * width + across + 2;
            usize::try_from(at).expect("a cell")
        };
        let link = &scene.topology.links[route.link];
        let columns = label_columns(link, &label);
        let cells =
            |down: i32| buffer.chars[cell(columns.start, down)..cell(columns.end, down)].concat();
        let inner = usize::try_from(columns.end - columns.start - 2).expect("a name");
        let before = usize::try_from(column - columns.start - 1).expect("a joint");
        let border = |left: char, joint: char, right: char| {
            let mut middle = vec!['─'; inner];
            middle[before] = joint;
            let middle: String = middle.into_iter().collect();
            format!("{left}{middle}{right}")
        };
        let [top, bottom, left, right] = if label.is_flat {
            ['─', '─', '┤', '├']
        } else {
            ['┴', '┬', '│', '│']
        };
        assert_eq!(cells(row - 1), border('╭', top, '╮'), "{route:?}");
        let name = link.path.label();
        let texts = inner - 2;
        assert_eq!(
            cells(row),
            format!("{left}\u{f0318} {name:<texts$}{right}"),
            "{route:?}"
        );
        let icon = cell(columns.start + 1, row);
        assert!(buffer.attrs[icon] & 2 != 0, "an icon is dim: {route:?}");
        let last_row = *label_rows(link, &label).end();
        assert_eq!(cells(last_row), border('╰', bottom, '╯'), "{route:?}");
        // The end of a line has its color; a line that moves has dots of another.
        let (end, last) = route.points[route.points.len() - 1];
        let wanted = buffer.fg[cell(end, last)];
        for at in [cell(columns.start, row - 1), cell(columns.end - 1, row)] {
            assert!(
                link.sender.is_some() || buffer.fg[at] == wanted,
                "a box of another color than its line: {route:?}"
            );
        }
    }

    #[test]
    fn a_narrow_window_keeps_the_title_and_tells_what_is_not_drawn() {
        for width in [80, 44, 36, 24] {
            let shown = rows(0, 9, (width, 30));
            let (title, footer) = (&shown[0], &shown[29]);
            assert!(title.contains("<amber-fox>"), "{width}: {title}");
            let has_gossip = title.contains("#misty-harbor 7");
            assert_eq!(has_gossip, width >= 44, "{width}: {title}");
            assert!(
                title.ends_with('╮'),
                "a pill on the corner at {width}: {title}"
            );
            let undrawn = Layout::new(&mock::at(0, 9), window((width, 50), None).0).undrawn;
            let warning = format!("{undrawn} links not drawn");
            let in_box = shown
                .iter()
                .any(|row| row.starts_with("│ ") && row.contains(&warning));
            assert!(!footer.contains("drawn"), "{width}: {footer}");
            // The line is under the graph, so a graph that scrolls shows it at its end.
            let scrolled = shown_at(0);
            scrolled.scroll((width, 30), 1000);
            let end = frame(&scrolled, (width, 30)).join("\n");
            assert_eq!(
                in_box || end.contains(&warning),
                undrawn > 0,
                "{width}: {end}"
            );
        }
    }

    #[test]
    fn the_tasks_and_the_log_keep_their_height_and_the_topology_has_the_rest() {
        for size in [
            (44, 30),
            (64, 50),
            (109, 40),
            (110, 24),
            (110, 40),
            (200, 28),
        ] {
            let shown = rows(60, 9, size);
            let row_of = |part: &str| {
                let row = shown.iter().position(|row| row.contains(part));
                i32::try_from(row.expect(part)).expect("a screen has few rows")
            };
            let panel = i32::from(PANEL);
            let below = if size.0 >= WIDE { 0 } else { panel };
            let tasks = size.1 - 1 - panel - below;
            assert_eq!(row_of("#misty-harbor"), 0, "the first row at {size:?}");
            assert_eq!(row_of("\u{f0756} tasks \u{e0b4} "), tasks, "{size:?}");
            assert_eq!(row_of("\u{f02da} logs \u{e0b4}"), tasks + below, "{size:?}");
            assert_eq!(row_of("q: quit"), size.1 - 1, "the last row at {size:?}");
            // The scroll uses this size, and the flexbox does not know it.
            assert_eq!(window(size, None), (size.0 - 4, tasks - 2 - 1), "{size:?}");
            for row in &shown[..shown.len() - 1] {
                let columns = i32::try_from(width::string_width(row))
                    .expect("a screen is narrow enough for i32");
                assert_eq!(columns, size.0, "a box is not full at {size:?}: {row}");
            }
        }
    }

    #[test]
    fn a_very_low_window_keeps_the_footer() {
        let shown = rows(60, 9, (64, 10));
        assert!(shown[9].contains("q: quit"), "{shown:?}");
    }

    #[test]
    fn a_scroll_moves_only_the_topology() {
        let size = (64, 50);
        let shown = shown_at(60);
        let before = frame(&shown, size);
        shown.scroll(size, 1000);
        let after = frame(&shown, size);
        assert_eq!(before[35..49], after[35..49], "the lower boxes");
        assert_eq!(before[..2], after[..2], "the title and the padding");
        assert!(after[1].trim_matches(['│', ' ']).is_empty(), "{after:?}");
        assert!(
            after.join("").contains("<green-heron>"),
            "the last peer: {after:?}"
        );
    }

    fn press(shown: &Shown, code: KeyCode, size: Size) -> ControlFlow<()> {
        on_event(shown, &Event::Key(KeyEvent::from(code)), size)
    }

    fn click(shown: &Shown, (column, row): (usize, usize), size: Size) {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            let mouse = MouseEvent {
                kind,
                column: u16::try_from(column).expect("the screen of a test is small"),
                row: u16::try_from(row).expect("the screen of a test is small"),
                modifiers: KeyModifiers::NONE,
            };
            assert!(
                on_event(shown, &Event::Mouse(mouse), size).is_continue(),
                "the mouse never quits: {mouse:?}"
            );
        }
    }

    #[test]
    fn tab_goes_to_each_peer_and_keeps_its_card_in_the_window() {
        for (index, size) in [(0, (64, 40)), (1, (120, 40)), (3, (64, 40))] {
            let shown = shown_at(60);
            set_story(&shown, 60, mock::SIZES[index]);
            let mut seen = BTreeSet::new();
            for _ in 0..mock::SIZES[index] {
                assert!(
                    press(&shown, KeyCode::Tab, size).is_continue(),
                    "tab selects and does not quit, {size:?}"
                );
                let peer = selected_peer(&shown).expect("tab always selects one");
                seen.insert(peer);
                let topology = mock::at(60, mock::SIZES[index]);
                let nickname = format!("<{}>", topology.peers[peer].nickname);
                let screen = frame(&shown, size);
                let rows = usize::try_from(window(size, None).1)
                    .expect("the window of the test has a positive height")
                    + 2;
                let graph = screen[1..rows].join("\n");
                assert!(
                    graph.contains(&nickname),
                    "{nickname} is not in view: {graph}"
                );
            }
            assert_eq!(seen.len(), mock::SIZES[index], "each peer once");
        }
    }

    #[test]
    fn a_click_selects_the_card_under_it_and_escape_goes_back() {
        for size in [(90, 80), (90, 40)] {
            let shown = shown_at(60);
            let before = frame(&shown, size);
            let row = before
                .iter()
                .skip(1)
                .position(|row| row.contains("<misty-owl>"));
            let row = row.expect("the peer of the test is on the screen") + 1;
            let byte = before[row]
                .find("<misty-owl>")
                .expect("the nickname is below the top of its own card");
            let column = before[row][..byte].chars().count();
            click(&shown, (column, row), size);
            assert_eq!(selected_peer(&shown), Some(3), "{size:?}");
            // The gap at the right of the card.
            click(&shown, (column + 17, row), size);
            assert_eq!(
                selected_peer(&shown),
                None,
                "the click lands outside each card, so it selects nothing: {size:?}"
            );
            click(&shown, (column, row), size);
            assert!(
                press(&shown, KeyCode::Esc, size).is_continue(),
                "the first esc only drops the selection, {size:?}"
            );
            assert_eq!(selected_peer(&shown), None, "{size:?}");
            assert!(
                press(&shown, KeyCode::Esc, size).is_break(),
                "the second one quits"
            );
        }
    }

    #[test]
    fn a_selected_peer_filters_the_tasks_and_the_logs() {
        let size = (160, 60);
        let shown = shown_at(50);
        let below = |peer| {
            shown.set_selected(Some(peer));
            let screen = frame(&shown, size);
            screen[screen.len() - usize::from(PANEL) - 1..].join("\n")
        };
        let wren = below(4);
        let first_row = &frame(&shown, size)[0];
        assert!(first_row.contains("\u{f167a} <swift-wren> "), "{first_row}");
        for title in ["\u{f0756} tasks", "\u{f02da} logs"] {
            let title = format!("{title} \u{e0b4} {PEER} <swift-wren> ");
            assert!(wren.contains(&title), "{title}: {wren}");
        }
        for part in [
            // One task that the selected peer does, and one that it gave away.
            "🔄 <swift-wren> ",
            "🔄 <misty-owl> ",
            // Another peer did it, but the task is one of the selected peer.
            "<misty-owl>    asks user",
            "<swift-wren>   quiet",
        ] {
            assert!(wren.contains(part), "{part}: {wren}");
        }
        for part in ["relay fallback", "<bold-cedar>"] {
            assert!(!wren.contains(part), "{part}: {wren}");
        }
        let observer = below(0);
        assert!(
            observer.contains("no tasks") && observer.contains("no events"),
            "{observer}"
        );
    }

    #[test]
    fn a_daemon_that_does_not_answer_is_in_the_title() {
        assert!(
            rows(148, 9, (80, 40))[0].contains("no answer for 3s"),
            "the lost daemon is told while it does not answer"
        );
        assert!(
            rows(145, 9, (80, 40))[0].contains("#misty-harbor"),
            "before the loss the gossip has its name"
        );

        // The title and the border keep their colors.
        let first_row = |step| {
            let shown = shown_at(step);
            let buffer = paint(&shown, (80, 40));
            let colors = buffer.fg[..80].iter().chain(&buffer.bg[..80]);
            let colors: BTreeSet<_> = colors.copied().collect();
            colors
        };
        assert_eq!(
            first_row(148),
            first_row(145),
            "the last answer stays on the screen"
        );
    }

    #[test]
    fn the_graph_does_not_move_while_only_the_pings_change() {
        let cards = |step| {
            let layout = Layout::new(&mock::at(step, 9), 100);
            let cards = layout.cards.into_iter();
            let places: Vec<_> = cards.map(|card| (card.left, card.top)).collect();
            places
        };
        for step in 21..70 {
            assert_eq!(cards(20), cards(step), "the graph jumps at step {step}");
        }
    }

    #[test]
    fn all_that_does_not_belong_to_the_selected_peer_is_dim() {
        const DIM: u8 = 2;
        let size = (120, 200);
        let shown = shown_at(60);
        shown.set_selected(Some(3));
        let buffer = paint(&shown, size);
        let is_dim = |(column, row): (i32, i32)| {
            let at = usize::try_from((row + 2) * size.0 + column + 2).expect("a cell");
            buffer.attrs[at] & DIM != 0
        };
        let scene = shown.scene(size);
        assert_eq!(scene.offset.max(0), 0, "the graph fits in this window");
        let place = |(column, row): (i32, i32)| (column, row - scene.offset);
        for card in &scene.layout.cards {
            // This node and the two peers with a link to the selected one.
            let is_related = [0, 3, 4].contains(&card.peer);
            let corner = place((card.left, card.top));
            assert_eq!(is_dim(corner), !is_related, "the card of {}", card.peer);
        }
        for route in &scene.layout.routes {
            let is_related = route.ends.0 == 3 || route.ends.1 == 3;
            // The end at the lower card is on no other line.
            let last = route.points[route.points.len() - 1];
            assert_eq!(is_dim(place(last)), !is_related, "{route:?}");
        }
    }

    #[test]
    fn only_the_selected_card_has_the_color_of_the_selection() {
        let size = (120, 200);
        let shown = shown_at(60);
        for peer in [0, 3, 8] {
            shown.set_selected(Some(peer));
            let buffer = paint(&shown, size);
            let scene = shown.scene(size);
            let corner = |card: &Card| {
                let at = (card.top - scene.offset + 2) * size.0 + card.left + 2;
                let at = usize::try_from(at).expect("a cell");
                assert_eq!(buffer.chars[at], "╭", "{card:?}");
                buffer.fg[at]
            };
            let mut cards = scene.layout.cards.iter();
            let selected = cards
                .find(|card| card.peer == peer)
                .expect("the layout places each peer");
            let all = scene.layout.cards.iter();
            let same = all.filter(|card| corner(card) == corner(selected));
            let same: Vec<usize> = same.map(|card| card.peer).collect();
            assert_eq!(
                same,
                [peer],
                "no other card has the color of the selection: {peer}"
            );
        }
    }

    #[test]
    fn each_card_shows_the_ping_or_for_how_long_the_peer_is_quiet() {
        let size = (120, 200);
        for step in [2, 60] {
            let screen = rows(step, 9, size);
            let topology = mock::at(step, 9);
            let scene = Scene::new(Rc::new(topology), Viewpoint::default(), size, &mut None);
            for card in &scene.layout.cards {
                let peer = &scene.topology.peers[card.peer];
                // Under the border, the nickname, the harness and the model.
                let row = usize::try_from(card.top + 4 - scene.offset + 2)
                    .expect("the card is below the top of the window");
                let text =
                    usize::try_from(card.width - 4).expect("a card is wider than its padding");
                let left = usize::try_from(card.left + 3).expect("a column");
                let shown: String = screen[row].chars().skip(left).take(text).collect();
                let expected = match (card.peer, peer.quiet, peer.ping) {
                    (0, ..) => continue,
                    (_, Some(quiet), _) => format!("\u{f04b2} quiet {quiet}s"),
                    (_, None, Some(ping)) => format!("\u{f0430} {ping}ms"),
                    (_, None, None) => "\u{f0430} –".to_owned(),
                };
                assert_eq!(shown.trim(), expected, "{} at step {step}", peer.nickname);
            }
        }
    }

    /// The column and the row of a text on the screen.
    fn find(screen: &[String], part: &str) -> (usize, usize) {
        let row = screen.iter().position(|row| row.contains(part));
        let row = row.unwrap_or_else(|| panic!("no {part} in {screen:#?}"));
        let byte = screen[row]
            .find(part)
            .expect("the caller saw the text in this row");
        (width::string_width(&screen[row][..byte]), row)
    }

    #[test]
    fn a_click_on_a_title_fills_the_window_and_esc_q_or_a_click_goes_back() {
        for size in [(80, 50), (150, 50)] {
            for (title, kind) in [
                ("#misty-harbor", Kind::Topology),
                ("\u{f0756} tasks", Kind::Tasks),
                ("\u{f02da} logs", Kind::Log),
            ] {
                let shown = shown_at(100);
                assert_fills_and_goes_back(&shown, (title, kind), size);
                assert!(
                    press(&shown, KeyCode::Char('q'), size).is_break(),
                    "with no full box, q quits: {title} at {size:?}"
                );
            }
        }
    }

    fn assert_fills_and_goes_back(shown: &Shown, (title, kind): (&str, Kind), size: Size) {
        let before = frame(shown, size);
        for back in [Some(KeyCode::Esc), Some(KeyCode::Char('q')), None] {
            click(shown, find(&before, title), size);
            assert_eq!(shown.full.peek(), Some(kind), "{title} at {size:?}");
            let full = frame(shown, size);
            assert_eq!(find(&full, title).1, 0, "the title is on the first row");
            assert!(full[48].starts_with('╰'), "the box ends over the footer");
            let titles = ["#misty-harbor", "\u{f0756} tasks", "\u{f02da} logs"];
            let text = full.join("\n");
            let shown_titles = titles.iter().filter(|name| text.contains(**name));
            assert_eq!(shown_titles.count(), 1, "only one box");
            if let Some(key) = back {
                assert!(press(shown, key, size).is_continue(), "it does not quit");
            } else {
                click(shown, find(&full, title), size);
            }
            assert_eq!(frame(shown, size), before, "all is as before");
        }
    }

    #[test]
    fn a_full_list_shows_each_entry_when_it_scrolls() {
        let size = (80, 12);
        let topology = mock::at(140, 9);
        let labels = topology.tasks.iter().map(|task| task.label.clone());
        let events = topology.log.iter();
        let events = events.map(|event| format!("{:<9}  {}", event.action, event.detail));
        let entries: [(Kind, Vec<String>); 2] = [
            (Kind::Tasks, labels.collect()),
            (Kind::Log, events.collect()),
        ];
        for (kind, texts) in entries {
            let shown = shown_at(140);
            shown.show_full(Some(kind));
            let mut seen = String::new();
            assert!(
                press(&shown, KeyCode::Home, size).is_continue(),
                "scrolling never quits: {size:?}"
            );
            for _ in 0..texts.len() {
                seen.push_str(&frame(&shown, size).join("\n"));
                assert!(
                    press(&shown, KeyCode::Char('j'), size).is_continue(),
                    "scrolling never quits: {size:?}"
                );
            }
            for text in &texts {
                // A long label is cut.
                let start: String = text.chars().take(16).collect();
                assert!(seen.contains(start.trim_end()), "{kind:?}: {text}");
            }
        }
    }

    #[test]
    fn the_columns_of_the_log_line_up_after_the_longest_nickname() {
        let size = (100, 60);
        let longest = |topology: &Topology| {
            let names = (0..topology.peers.len()).map(|peer| topology.name(peer));
            names.map(|name| width::string_width(&name)).max()
        };
        for (index, step) in [(0, 60), (1, 100), (2, 140)] {
            let shown = shown_at(step);
            set_story(&shown, step, mock::SIZES[index]);
            shown.show_full(Some(Kind::Log));
            let topology = mock::at(step, mock::SIZES[index]);
            // The border, the padding, the time, and two gaps.
            let start = 2 + 8 + 2 + longest(&topology).expect("a peer") + 2;
            let screen = frame(&shown, size);
            for event in topology.log.iter().rev().take(20) {
                assert_log_row(&screen, &topology, (event, start));
            }
        }
    }

    /// The action of `event` starts at the column `start`, and its detail follows.
    fn assert_log_row(screen: &[String], topology: &Topology, (event, start): (&LogEvent, usize)) {
        let row: Option<&String> = screen.iter().find(|row| {
            row.contains(&event.time)
                && row.contains(&topology.actor_name(&event.actor))
                && row.contains(event.action)
        });
        let row = row.unwrap_or_else(|| panic!("{event:?}"));
        let rest: String = row.chars().skip(start).collect();
        assert!(rest.starts_with(event.action), "{event:?}: {row}");
        let detail: String = rest.chars().skip(9 + 2).collect();
        let head: String = event.detail.chars().take(12).collect();
        assert!(detail.starts_with(&head), "{event:?}: {row}");
    }

    /// The tasks box is the left one of its band.
    fn task_cells(screen: &[String]) -> impl Iterator<Item = &str> {
        screen.iter().filter_map(|row| row.split("││").next())
    }

    #[test]
    fn a_task_row_names_the_worker_also_when_it_is_the_selected_peer() {
        let shown = shown_at(50);
        let row_of = |selected, label: &str| {
            shown.set_selected(selected);
            let screen = frame(&shown, (160, 60));
            let is_row = |cell: &&str| cell.starts_with("│ 🔄 ") && cell.contains(label);
            let found = task_cells(&screen).find(is_row);
            found
                .expect("the story has this task at step 50")
                .to_owned()
        };
        for (selected, label, name) in [
            (None, "render the graph", "<swift-wren>"),
            (None, "choose the edge routing", "<misty-owl>"),
            // The selected peer does the one and sent the other.
            (Some(4), "render the graph", "<swift-wren>"),
            (Some(4), "choose the edge routing", "<misty-owl>"),
        ] {
            let row = row_of(selected, label);
            assert!(row.starts_with(&format!("│ 🔄 {name} ")), "{row}");
            let has_arrow = row.contains('→') || row.contains('←');
            assert!(!has_arrow && row.matches('<').count() == 1, "{row}");
        }
    }

    #[test]
    fn the_columns_of_the_tasks_are_as_wide_as_the_rows_in_view() {
        let size = (100, 60);
        let shown = shown_at(20);
        for step in 20..mock::LENGTH {
            set_story(&shown, step, 9);
            let topology = mock::at(step, 9);
            let in_view = tasks_of(&topology, None).into_iter().take(5);
            let workers = in_view.clone().map(|task| topology.name(task.worker));
            let name = workers.map(|name| width::string_width(&name)).max();
            let states = in_view
                .clone()
                .map(|task| width::string_width(&state_text(task)));
            let state = states.max();
            let (name, state) = name.zip(state).expect("the story has tasks from step 20");
            let screen = frame(&shown, size);
            for task in in_view {
                let worker = topology.name(task.worker);
                let is_of_task =
                    |cell: &&str| cell.contains(&worker) && cell.contains(task.label.as_str());
                let row = task_cells(&screen).find(is_of_task);
                let row = row.unwrap_or_else(|| panic!("{task:?} at step {step}"));
                let byte = row
                    .find(task.label.as_str())
                    .expect("the row was found by it");
                // The border, the padding and an emoji of two cells, which is one character.
                let place = 2 + 2 + name + 2 + state + 2;
                assert_eq!(row[..byte].chars().count(), place, "{row}");
            }
        }
    }

    #[test]
    fn the_open_tasks_come_before_the_closed_ones() {
        let topology = mock::at(mock::LENGTH - 1, 9);
        let open = tasks_of(&topology, None)
            .into_iter()
            .map(|task| task.state.is_open());
        let open: Vec<bool> = open.collect();
        assert!(open.is_sorted_by(|left, right| left >= right), "{open:?}");
        assert!(
            open.contains(&false),
            "the story has closed tasks by its end"
        );
    }

    #[test]
    fn a_narrow_task_list_cuts_the_label_before_it_drops_the_age() {
        let row_of = |columns| {
            let shown = shown_at(50);
            let screen = frame(&shown, (columns, 60));
            let found = screen
                .into_iter()
                .find(|row| row.contains("│ 🔄 <swift-wren>  "));
            found.expect("the story has this task at step 50")
        };
        let narrow = row_of(50);
        assert!(
            narrow.contains("… "),
            "the label gives its room first: {narrow}"
        );
        assert!(
            narrow.ends_with("26s │"),
            "the age is still there: {narrow}"
        );
        let narrower = row_of(46);
        assert!(!narrower.contains("26s"), "then the age goes: {narrower}");
    }

    #[test]
    fn a_line_has_a_color_only_when_it_belongs_to_the_selected_peer() {
        let size = (120, 120);
        let shown = shown_at(60);
        let ends = |selected| {
            shown.set_selected(selected);
            let buffer = paint(&shown, size);
            let scene = shown.scene(size);
            let routes = scene.layout.routes.iter().filter(|route| {
                // A dot has its own color.
                scene.topology.links[route.link].sender.is_none()
            });
            let colors = routes.map(|route| {
                let (column, row) = route.points[route.points.len() - 1];
                let at = (row - scene.offset + 2) * size.0 + column + 2;
                let color = buffer.fg[usize::try_from(at).expect("a cell")];
                (route.ends, color)
            });
            let colors: Vec<_> = colors.collect();
            colors
        };
        let plain = ends(None);
        let gray = plain[0].1;
        assert!(plain.iter().all(|(_, color)| *color == gray), "{plain:?}");
        for ((one, two), color) in ends(Some(3)) {
            let is_related = one == 3 || two == 3;
            assert_eq!(color != gray, is_related, "{one} to {two}");
        }
    }

    #[test]
    fn the_links_of_the_selected_peer_have_the_color_of_its_card_whatever_their_type() {
        let size = (120, 120);
        let shown = shown_at(60);
        shown.set_selected(Some(0));
        let buffer = paint(&shown, size);
        let scene = shown.scene(size);
        let cell = |column: i32, row: i32| {
            let at = (row - scene.offset + 2) * size.0 + column + 2;
            usize::try_from(at).expect("a cell")
        };
        let card = scene.layout.cards.iter().find(|card| card.peer == 0);
        let card = card.expect("the selected peer has a card");
        let selected = buffer.fg[cell(card.left, card.top)];
        let is_in_a_card = |column: i32, row: i32| {
            scene.layout.cards.iter().any(|peer_card| {
                (peer_card.left..peer_card.left + peer_card.width).contains(&column)
                    && (peer_card.top..peer_card.top + peer_card.height).contains(&row)
            })
        };
        // Each cell that a segment of a line goes over, out of the cards.
        let cells_of = |pair: &[(i32, i32)]| {
            let ((from, top), (to, bottom)) = (pair[0], pair[1]);
            let columns = from.min(to)..=from.max(to);
            columns.flat_map(move |column| {
                (top.min(bottom)..=top.max(bottom)).map(move |row| (column, row))
            })
        };
        let mut types = BTreeSet::new();
        for route in &scene.layout.routes {
            let link = &scene.topology.links[route.link];
            if link.ends.0 != 0 && link.ends.1 != 0 {
                continue;
            }
            types.insert(link.path.label());
            let places = route.points.windows(2).flat_map(cells_of);
            let places = places.filter(|&(column, row)| !is_in_a_card(column, row));
            for (column, row) in places {
                let at = cell(column, row);
                let is_empty = buffer.chars[at].trim().is_empty();
                assert!(
                    is_empty || buffer.fg[at] == selected,
                    "{column},{row} of {route:?}"
                );
            }
        }
        assert_eq!(
            types.len(),
            3,
            "the mock has a link of 3 types here: {types:?}"
        );
    }

    #[test]
    fn a_card_has_one_empty_column_at_each_side() {
        let size = (120, 200);
        let mut topology = mock::at(60, 9);
        topology.peers[1].nickname = "a-nickname-that-is-too-long".to_owned();
        topology.peers[2].model = Some("a model with a long name".to_owned());
        let scene = Scene::new(Rc::new(topology), Viewpoint::default(), size, &mut None);
        let mut view = Some(scene.view(size, 0));
        let mut app = Runtime::terminal(Box::pin(
            #[coroutine]
            static move || {
                while let Some(view) = view.take() {
                    yield Step::View(view);
                }
            },
        ));
        let buffer = render_frame(&mut app, &mut LayoutState::new(), None, size).1;
        for card in &scene.layout.cards {
            let touches = assert_fits_its_text(&buffer, (size.0, scene.offset), card);
            // The nickname and the model that are too long for a card.
            assert!(touches || ![1, 2].contains(&card.peer), "{card:?}");
        }
    }

    /// Whether a text of `card` fills all that the padding leaves.
    fn assert_fits_its_text(
        buffer: &ScreenBuffer,
        (width, offset): (i32, i32),
        card: &Card,
    ) -> bool {
        let at = |row: i32, column: i32| {
            let at = (row - offset + 2) * width + column + 2;
            usize::try_from(at).expect("a cell")
        };
        let mut touches = false;
        for row in card.top + 1..card.top + card.height - 1 {
            let is_empty = |column: i32| buffer.chars[at(row, column)].trim().is_empty();
            for column in [card.left + 1, card.left + card.width - 2] {
                assert!(is_empty(column), "{card:?} at {column}, {row}");
            }
            let ends = [card.left + 2, card.left + card.width - 3];
            touches |= ends.iter().all(|column| !is_empty(*column));
        }
        // No empty row at the top or at the bottom.
        for row in [card.top + 1, card.top + card.height - 2] {
            let first = at(row, card.left + 1);
            let last =
                first + usize::try_from(card.width - 2).expect("a card is wider than its border");
            let text = buffer.chars[first..last].concat();
            assert!(!text.trim().is_empty(), "{card:?} at {row}");
        }
        touches
    }

    #[test]
    fn a_card_has_the_average_progress_of_the_open_tasks_of_its_peer() {
        let size = (120, 200);
        let mut counts = BTreeSet::new();
        for step in [2, 30, 60, 100, 150] {
            let screen = rows(step, 9, size);
            let scene = Scene::new(
                Rc::new(mock::at(step, 9)),
                Viewpoint::default(),
                size,
                &mut None,
            );
            for card in &scene.layout.cards {
                counts.extend(assert_progress(&screen, &scene, card));
            }
        }
        assert!(counts.contains(&0) && counts.contains(&1), "{counts:?}");
        assert!(counts.iter().any(|count| *count > 1), "{counts:?}");
    }

    /// The bar of `card` shows the average progress of its open tasks. It gives their count,
    /// if the card is in the window.
    fn assert_progress(screen: &[String], scene: &Scene, card: &Card) -> Option<i32> {
        let tasks = scene.topology.tasks.iter();
        let open = tasks.filter(|task| task.state.is_open() && task.is_of(card.peer));
        let percents: Vec<i32> = open.filter_map(|task| task.percent).collect();
        let last = usize::try_from(card.top + card.height - 2 - scene.offset + 2);
        let left = usize::try_from(card.left + 4).expect("a column");
        let row = screen.get(last.expect("the card is below the top of the window"))?;
        let text: String = row.chars().skip(left).take(12).collect();
        let count = i32::try_from(percents.len()).expect("the mock has few tasks");
        if count == 0 {
            assert!(!text.contains('○'), "{card:?}: {text}");
            return Some(count);
        }
        let full = (percents.iter().sum::<i32>() / count + 5) / 10;
        let full = usize::try_from(full).expect("a count");
        let bar = format!("{}{}", "●".repeat(full), "○".repeat(10 - full));
        assert_eq!(text, format!("\u{f0756} {bar}"), "{card:?}");
        Some(count)
    }

    #[test]
    fn the_observer_has_its_color_only_while_no_peer_is_selected() {
        const DIM: u8 = 2;
        let size = (120, 200);
        let shown = shown_at(60);
        let scene = shown.scene(size);
        let is_linked = |one, two| {
            let mut ends = scene.topology.links.iter().map(|link| link.ends);
            ends.any(|ends| ends == (one, two) || ends == (two, one))
        };
        let peers = scene.topology.peers.len();
        let linked = (1..peers).find(|peer| is_linked(0, *peer));
        let linked = linked.expect("the mock links this node to a peer");
        let apart = (1..peers).find(|peer| !is_linked(0, *peer));
        let apart = apart.expect("the mock has a peer with no link to this node");
        let far = (1..peers).find(|peer| *peer != apart && !is_linked(apart, *peer));
        let far = far.expect("the mock has 2 peers with no link between them");
        // The color and the dimness of the left border of a card.
        let border = |selected, peer| {
            shown.set_selected(selected);
            let buffer = paint(&shown, size);
            let drawn = shown.scene(size);
            let mut cards = drawn.layout.cards.iter();
            let card = cards
                .find(|card| card.peer == peer)
                .expect("each peer has a card");
            let at = (card.top + 1 - drawn.offset + 2) * size.0 + card.left + 2;
            let at = usize::try_from(at).expect("the card is in the window");
            (buffer.fg[at], buffer.attrs[at] & DIM != 0)
        };
        let alone = border(None, 0);
        let selected = border(Some(0), 0);
        let dimmed = border(Some(apart), far);
        let beside = border(Some(linked), 0);
        assert_eq!(
            beside,
            border(Some(0), linked),
            "a linked observer is as any linked peer"
        );
        assert_ne!(beside.0, alone.0, "one card looks selected");
        assert!(!beside.1, "a linked card is not dim");
        assert!(dimmed.1, "the peer with no link to the selected one is dim");
        assert_eq!(
            border(Some(apart), 0),
            dimmed,
            "an unlinked observer is as any unlinked peer"
        );
        assert_ne!(
            selected, alone,
            "a selected observer has the color of the selection"
        );
        assert_eq!(
            selected,
            border(Some(linked), linked),
            "as any selected peer"
        );
        assert_eq!(border(None, 0), alone, "the color comes back");
    }

    #[test]
    fn the_border_tells_the_observer_and_a_quiet_peer_from_the_others() {
        let size = (120, 90);
        let shown = shown_at(60);
        let buffer = paint(&shown, size);
        let scene = shown.scene(size);
        let color = |card: &Card, column: i32, row: i32| {
            let at = (card.top + row - scene.offset + 2) * size.0 + card.left + column + 2;
            buffer.fg[usize::try_from(at).expect("a cell")]
        };
        let attrs = |card: &Card, column: i32, row: i32| {
            let at = (card.top + row - scene.offset + 2) * size.0 + card.left + column + 2;
            buffer.attrs[usize::try_from(at).expect("a cell")]
        };
        let find = |is_wanted: &dyn Fn(usize) -> bool| {
            let mut cards = scene.layout.cards.iter();
            cards
                .find(|card| is_wanted(card.peer))
                .expect("the mock has such a peer at this step")
        };
        let peers = &scene.topology.peers;
        let observer = find(&|peer| peer == 0);
        let quiet = find(&|peer| peer != 0 && peers[peer].quiet.is_some());
        let plain = find(&|peer| peer != 0 && peers[peer].quiet.is_none());
        let borders = [observer, quiet, plain].map(|card| color(card, 0, 1));
        let distinct: BTreeSet<_> = borders.iter().collect();
        assert_eq!(distinct.len(), 3, "{borders:?}");
        let names = [observer, quiet, plain].map(|card| color(card, 4, 1));
        let of_names: BTreeSet<_> = names.iter().collect();
        assert_eq!(of_names.len(), 1, "{names:?}");
        let texts = [quiet, plain].into_iter();
        let texts = texts.flat_map(|card| (1..card.height - 1).map(move |row| (card, row)));
        for (card, row) in texts {
            // `quiet 42s` has the color of the border.
            let is_quiet = card.peer == quiet.peer && row == 4;
            let expected = if is_quiet { borders[1] } else { names[0] };
            assert_eq!(color(card, 4, row), expected, "{card:?} at {row}");
            let is_dim = |column| attrs(card, column, row) & 2 != 0;
            assert!(
                is_dim(2) && !is_dim(4),
                "only the icon is dim: {card:?} at {row}"
            );
        }
    }

    fn is_linked(topology: &Topology, (one, two): (usize, usize)) -> bool {
        let mut links = topology.links.iter();
        links.any(|link| [(one, two), (two, one)].contains(&link.ends))
    }

    fn assert_dim(
        buffer: &ScreenBuffer,
        (width, offset): (i32, i32),
        card: &Card,
        is_wanted: bool,
    ) {
        const DIM: u8 = 2;
        for row in 0..card.height {
            // The border, and the text after the icon.
            let column = if row == 0 || row == card.height - 1 {
                0
            } else {
                4
            };
            let at = (card.top + row - offset + 2) * width + card.left + column + 2;
            let at = usize::try_from(at).expect("a cell");
            // A row that waits for a harness or a model has no text to dim.
            let is_dim = buffer.attrs[at] & DIM != 0;
            let is_blank = buffer.chars[at].trim().is_empty();
            assert!(is_blank || is_dim == is_wanted, "{card:?} at {row}");
        }
    }

    #[test]
    fn only_the_direct_connections_of_the_selected_peer_are_not_dim() {
        let size = (120, 200);
        let shown = shown_at(60);
        for selected in 0..9 {
            shown.set_selected(Some(selected));
            let buffer = paint(&shown, size);
            let scene = shown.scene(size);
            for card in &scene.layout.cards {
                let is_bright =
                    card.peer == selected || is_linked(&scene.topology, (selected, card.peer));
                let place = (size.0, scene.offset);
                assert_dim(&buffer, place, card, !is_bright);
            }
        }
    }

    /// A source that hands out what a test puts in it.
    #[derive(Default)]
    struct Fed(Rc<RefCell<Option<Topology>>>);

    impl Source for Fed {
        fn poll(&mut self) -> Option<Topology> {
            self.0.borrow_mut().take()
        }
    }

    #[test]
    fn a_daemon_that_does_not_answer_is_in_the_title_of_a_full_list() {
        for kind in [Kind::Tasks, Kind::Log] {
            let shown = shown_at(148);
            shown.show_full(Some(kind));
            let title = frame(&shown, (80, 40))[0].clone();
            assert!(title.contains("no answer for 3s"), "{kind:?}: {title}");
        }
    }

    #[test]
    fn the_titles_of_a_selected_peer_name_it_as_the_topology_box_does() {
        let shown = one_gossip(60, mock::SIZES[0]);
        let size = (120, 60);
        assert!(
            press(&shown, KeyCode::Tab, size).is_continue(),
            "a selection keeps the screen open"
        );
        let peer = selected_peer(&shown).expect("tab selects a peer");
        let named = format!("{PEER} {}", shown.topology.get().name(peer));
        let first = frame(&shown, size)[0].clone();
        assert!(
            first.contains(&named),
            "the pill of the topology box: {first}"
        );
        for (label, kind) in [(" tasks ", Kind::Tasks), (" logs ", Kind::Log)] {
            let boxed = frame(&shown, size);
            let row = boxed.iter().find(|row| row.contains(label));
            let row = row.expect("the box is on the screen at this size");
            let pill = format!("{label}\u{e0b4} {named} ");
            assert!(
                row.contains(&pill),
                "nothing is full screen yet, {kind:?}: {row}"
            );
            shown.show_full(Some(kind));
            let top = frame(&shown, size)[0].clone();
            assert!(top.contains(&pill), "full screen, {kind:?}: {top}");
            shown.show_full(None);
        }
    }

    /// The left and right columns of each box on the line that has the title of the log.
    fn boxes_of_the_lists(screen: &[String]) -> (usize, [(usize, usize); 2]) {
        let row = screen.iter().position(|row| row.contains(" logs "));
        let row = row.expect("the log has its title at this size");
        let corners = |wanted: char| {
            let cells = screen[row].chars().enumerate();
            let found = cells.filter(|(_, cell)| *cell == wanted);
            let columns: Vec<usize> = found.map(|(column, _)| column).collect();
            columns
        };
        let (left, right) = (corners('╭'), corners('╮'));
        assert_eq!((left.len(), right.len()), (2, 2), "{}", screen[row]);
        (row, [(left[0], right[0]), (left[1], right[1])])
    }

    #[test]
    fn the_tasks_and_the_log_get_the_same_width_side_by_side() {
        for width in [WIDE, 150, 257] {
            let cells = usize::try_from(width).expect("a test screen has a small width");
            let mut wordy = mock::at(60, mock::SIZES[0]);
            for task in &mut wordy.tasks {
                task.label = "a label ".repeat(40);
            }
            let mut silent = mock::at(60, mock::SIZES[0]);
            silent.log.clear();
            for (topology, selected) in [
                (mock::at(60, mock::SIZES[0]), None),
                (mock::at(60, mock::SIZES[0]), Some(3)),
                (wordy, None),
                (silent, None),
            ] {
                let shown = Shown::new(topology, Mock::default());
                shown.set_selected(selected);
                let size = (width, 60);
                let screen = frame(&shown, size);
                let (row, [first, log]) = boxes_of_the_lists(&screen);
                let wide = |(left, right): (usize, usize)| right - left + 1;
                assert_eq!(
                    (first.0, log.0, log.1),
                    (0, first.1 + 1, cells - 1),
                    "the two fill the row at {width}"
                );
                assert_eq!(
                    wide(first),
                    cells.div_ceil(2),
                    "the odd column goes to the tasks at {width}, {selected:?}"
                );
                // A click on the title of the log opens it.
                click(&shown, (log.0 + 3, row), size);
                assert_eq!(shown.full.get(), Some(Kind::Log), "at {width}");
            }
        }
    }

    fn footer_of(shown: &Shown, size: Size) -> String {
        let screen = frame(shown, size);
        screen[screen.len() - 1].trim().to_owned()
    }

    /// A screen with 1 gossip, as `agent-gossip dash` has it: the mock has more.
    fn one_gossip(step: i32, peers: usize) -> Shown {
        Shown::new(mock::at(step, peers), Fed::default())
    }

    #[test]
    fn with_nothing_selected_the_footer_names_the_keys_that_work() {
        let shown = one_gossip(60, mock::SIZES[0]);
        assert_eq!(
            footer_of(&shown, (160, 30)),
            "q: quit   tab: select   j/k: scroll",
            "as a real gossip has it"
        );
        assert_eq!(
            footer_of(&one_gossip(60, 2), (160, 90)),
            "q: quit   tab: select",
            "nothing to scroll"
        );
    }

    #[test]
    fn with_a_peer_selected_the_footer_puts_the_way_back_first() {
        let shown = one_gossip(60, mock::SIZES[0]);
        shown.set_selected(Some(4));
        assert_eq!(
            footer_of(&shown, (160, 30)),
            "esc: back   tab: next   j/k: scroll   q: quit",
            "esc drops the selection, so q is the way out of the screen"
        );
        assert_eq!(
            footer_of(&shown, (26, 30)),
            "esc: back   tab: next",
            "whole keys go from the right"
        );
    }

    #[test]
    fn with_a_box_full_the_footer_says_how_to_leave_it() {
        let shown = one_gossip(60, mock::SIZES[0]);
        shown.show_full(Some(Kind::Log));
        shown.set_selected(Some(4));
        assert_eq!(
            footer_of(&shown, (160, 12)),
            "esc, q: back   tab: select   j/k: scroll",
            "q does not quit from a full box"
        );
        assert_eq!(
            footer_of(&shown, (160, 90)),
            "esc, q: back   tab: select",
            "nothing to scroll"
        );
    }

    #[test]
    fn a_source_with_more_gossips_adds_its_key_at_the_end() {
        assert_eq!(
            footer_of(&shown_at(60), (160, 30)),
            "q: quit   tab: select   j/k: scroll   m: mock size",
            "only the mock switches"
        );
    }

    #[test]
    fn p_does_nothing() {
        let size = (120, 70);
        let fed = Fed::default();
        let next = Rc::clone(&fed.0);
        let shown = Shown::new(mock::at(60, 3), fed);
        assert!(
            press(&shown, KeyCode::Char('p'), size).is_continue(),
            "no quit"
        );
        next.replace(Some(mock::at(60, 9)));
        shown.tick();
        assert!(
            frame(&shown, size)[0].contains("#misty-harbor 8"),
            "the screen still polls"
        );
    }

    #[test]
    fn a_peer_that_reports_no_task_is_not_told_as_one_with_none() {
        let mut topology = mock::at(60, 3);
        topology.peers[1].reports_tasks = false;
        topology.tasks.clear();
        let shown = Shown::new(topology, Fed::default());
        shown.set_selected(Some(1));
        let screen = frame(&shown, (160, 40)).join("\n");
        assert!(screen.contains("no task report"), "{screen}");
        assert!(!screen.contains("no tasks"), "{screen}");
    }

    #[test]
    fn the_selection_stays_on_its_peer_when_the_peers_change_places() {
        let shown = shown_at(60);
        shown.set_selected(Some(2));
        let mut moved = mock::at(60, 9);
        moved.peers.swap(2, 3);
        moved.links.clear();
        moved.tasks.clear();
        shown.topology.set(Rc::new(moved));
        assert_eq!(
            selected_peer(&shown),
            Some(3),
            "its key went to the place 3"
        );
    }

    #[test]
    fn what_a_source_does_not_know_is_not_made_up() {
        let size = (160, 70);
        let mut topology = mock::at(60, 3);
        for peer in &mut topology.peers {
            peer.reports_tasks = false;
        }
        for task in &mut topology.tasks {
            task.percent = None;
            task.age = None;
        }
        let shown = Shown::new(topology, Fed::default());
        shown.set_selected(Some(1));
        let screen = frame(&shown, size).join("\n");
        assert!(screen.contains("working"), "{screen}");
        assert!(!screen.contains('○'), "no bar without a percent: {screen}");
    }

    /// Where each card is, by the key of its peer.
    fn places(shown: &Shown, size: Size) -> BTreeMap<String, (i32, i32, i32)> {
        let scene = shown.scene(size);
        let cards = scene.layout.cards.iter();
        cards
            .map(|card| {
                let key = scene.topology.peers[card.peer].key.clone();
                (key, (card.left, card.top, card.width))
            })
            .collect()
    }

    /// The keys of the cards of each line, from the left to the right.
    fn line_keys(shown: &Shown, size: Size) -> Vec<String> {
        let places = places(shown, size);
        let mut cards: Vec<_> = places.into_iter().collect();
        cards.sort_by_key(|(_, (left, top, ..))| (*top, *left));
        cards.into_iter().map(|(key, _)| key).collect()
    }

    /// `topology` with its peers, but the observer, in the opposite order.
    fn reversed(topology: &Topology) -> Topology {
        let count = topology.peers.len();
        let moved = |index: usize| if index == 0 { 0 } else { count - index };
        let mut other = topology.clone();
        other.peers[1..].reverse();
        for link in &mut other.links {
            link.ends = (moved(link.ends.0), moved(link.ends.1));
            link.sender = link.sender.map(moved);
        }
        for task in &mut other.tasks {
            task.sender = moved(task.sender);
            task.worker = moved(task.worker);
        }
        other.log.clear();
        other
    }

    fn put(shown: &Shown, topology: Topology) {
        shown.topology.set(Rc::new(topology));
    }

    /// The story with all that can arrive late held back until `step` reaches `late`: the
    /// harness, model, pane and computer of each agent, the role of another observer, its links
    /// and its tasks.
    fn arriving(step: i32, peers: usize, late: i32) -> Topology {
        let mut topology = mock::at(step, peers);
        if step < late {
            for peer in topology.peers.iter_mut().skip(1) {
                peer.harness = None;
                peer.model = None;
                peer.pane = None;
                peer.computer = None;
            }
            topology.links.clear();
            topology.tasks.clear();
        } else {
            topology.peers[2].is_observer = true;
        }
        topology
    }

    /// The column, the row on the screen and the width of each card, by the key of its peer.
    fn screen_places(shown: &Shown, size: Size) -> BTreeMap<String, (i32, i32, i32)> {
        let scene = shown.scene(size);
        let cards = scene.layout.cards.iter().map(|card| {
            let place = (card.left, card.top - scene.offset, card.width);
            (scene.topology.peers[card.peer].key.clone(), place)
        });
        cards.collect()
    }

    #[test]
    fn only_a_node_or_a_new_size_moves_a_card() {
        for size in [(80, 24), (80, 90), (160, 60)] {
            for count in [3, 9] {
                assert_still_in_the_story(size, count);
            }
        }
    }

    fn assert_still_in_the_story(size: Size, count: usize) {
        let shown = Shown::new(arriving(0, count, 30), Mock::default());
        let mut still = BTreeMap::new();
        for step in 0..mock::LENGTH {
            put(&shown, arriving(step, count, 30));
            let now = screen_places(&shown, size);
            // One picture for each set of peers.
            let peers: Vec<String> = now.keys().cloned().collect();
            let before = still.entry(peers).or_insert_with(|| now.clone());
            assert_eq!(&now, before, "{count} at {size:?}, step {step}");
        }
    }

    #[test]
    fn no_card_moves_while_the_same_peers_are_there() {
        let size = (150, 60);
        let shown = shown_at(60);
        let start = places(&shown, size);
        for step in 60..120 {
            set_story(&shown, step, 9);
            assert_eq!(places(&shown, size), start, "at step {step}");
        }
    }

    #[test]
    fn no_state_of_a_peer_or_a_link_moves_a_card() {
        let size = (150, 60);
        let shown = shown_at(60);
        let base = mock::at(60, 9);
        let start = places(&shown, size);
        for ping in [1, 22, 333, 4444, 55555] {
            let mut next = base.clone();
            for peer in &mut next.peers[1..] {
                peer.ping = Some(ping);
            }
            put(&shown, next);
            assert_eq!(places(&shown, size), start, "a ping of {ping}");
        }
        let mut quiet = base.clone();
        for peer in &mut quiet.peers[1..] {
            peer.quiet = Some(i32::MAX);
            peer.ping = None;
        }
        put(&shown, quiet);
        assert_eq!(places(&shown, size), start, "all quiet");
        let mut unlinked = base.clone();
        unlinked.links.clear();
        put(&shown, unlinked);
        assert_eq!(places(&shown, size), start, "no links");
        let mut meshed = base.clone();
        let count = meshed.peers.len();
        for one in 1..count {
            let ends = (one, one % (count - 1) + 1);
            meshed.links.push(Link {
                ends,
                path: Path::Relay,
                place: None,
                sender: None,
            });
        }
        put(&shown, meshed);
        let grown = places(&shown, size);
        for (key, (left, top, width)) in &start {
            let new = grown[key];
            assert_eq!((new.0, new.2), (*left, *width), "more links move no column");
            assert!(new.1 >= *top, "a card went up");
        }
        // The rows that they took stay.
        let kept = grown;
        let mut lost = base.clone();
        lost.lose(40);
        put(&shown, lost);
        assert_eq!(places(&shown, size), kept, "no daemon");
        put(&shown, reversed(&base));
        assert_eq!(places(&shown, size), kept, "another order of the peers");
        put(&shown, base);
        shown.set_selected(Some(3));
        shown.show_full(Some(Kind::Tasks));
        assert_eq!(places(&shown, size), kept, "another box fills the window");
    }

    const KINDS: [(Computer, char); 5] = [
        (Computer::Laptop, '\u{f0322}'),
        (Computer::Desktop, '\u{f01c4}'),
        (Computer::Mini, '\u{f099f}'),
        (Computer::Tower, '\u{f01c5}'),
        (Computer::Server, '\u{f048b}'),
    ];
    /// Of the second line of a box, whatever the place.
    const REACH: char = '\u{f0352}';

    /// The mock with peer 1 selected, each link a `udp` one of `place`, and each computer of
    /// `kind`.
    fn drawn_with(place: Option<Place>, kind: Option<Computer>) -> Shown {
        let shown = shown_at(60);
        let mut topology = mock::at(60, 9);
        for link in &mut topology.links {
            link.path = Path::Udp;
            link.place = place;
        }
        for peer in &mut topology.peers {
            peer.computer = kind;
        }
        put(&shown, topology);
        shown.set_selected(Some(1));
        shown
    }

    /// The rows of the first box that names a `udp` link, from its top to its bottom, cut to its
    /// columns.
    fn udp_box(shown: &Shown) -> Vec<String> {
        let chars_of = |row: &String| -> Vec<char> { row.chars().collect() };
        let screen_rows = frame(shown, (150, 60));
        let rows: Vec<Vec<char>> = screen_rows.iter().map(chars_of).collect();
        let name: Vec<char> = "\u{f0318} udp".chars().collect();
        let column_in = |cells: &Vec<char>| cells.windows(name.len()).position(|part| part == name);
        let mut named = rows.iter().enumerate();
        let (row, column) = named
            .find_map(|(row, cells)| Some((row, column_in(cells)?)))
            .expect("the selected peer has a link with a box");
        let left = column - 1;
        let top = &rows[row - 1];
        let right = (column..top.len())
            .find(|&at| top[at] == '╮')
            .expect("no line goes through the corner that closes the top");
        let cut = |cells: &Vec<char>| -> String {
            let part = cells.iter().skip(left).take(right - left + 1);
            part.collect()
        };
        let mut lines = vec![cut(top)];
        for cells in &rows[row..] {
            let line = cut(cells);
            let is_bottom = line.starts_with('╰');
            lines.push(line);
            if is_bottom {
                break;
            }
        }
        lines
    }

    #[test]
    fn a_link_with_a_place_has_a_box_of_4_rows_that_names_it() {
        let places = [
            (Place::Local, "local"),
            (Place::Network, "network"),
            (Place::Internet, "internet"),
        ];
        let kinds = KINDS.iter().map(|&(kind, _)| Some(kind)).chain([None]);
        for kind in kinds {
            for (place, word) in places {
                let lines = udp_box(&drawn_with(Some(place), kind));
                assert_eq!(lines.len(), 4, "{word} {kind:?}: {lines:#?}");
                let told = format!("{REACH} {word}");
                assert!(lines[2].contains(&told), "{told}: {lines:#?}");
            }
        }
    }

    #[test]
    fn a_link_with_no_place_has_a_box_of_3_rows() {
        let lines = udp_box(&drawn_with(None, Some(Computer::Mini)));
        assert_eq!(lines.len(), 3, "no row is kept for a place: {lines:#?}");
    }

    #[test]
    fn a_card_shows_the_icon_of_a_known_computer_and_an_observer_shows_none() {
        let size = (150, 60);
        let icons_of = |shown: &Shown, peer: usize| -> Vec<char> {
            let card = card_of(shown, size, peer);
            let cell = |value: i32| usize::try_from(value).expect("a card is on the screen");
            let screen_rows = frame(shown, size);
            // The border and the padding are over the first row of the window.
            let top = card.top - shown.scene(size).offset + 1 + i32::from(BOX_PADDING.top);
            let card_rows = &screen_rows[cell(top)..cell(top + card.height)];
            let inside = card_rows.iter().flat_map(|row| {
                let cells = row.chars().skip(cell(card.left));
                cells.take(cell(card.width))
            });
            let known = |found: &char| KINDS.iter().any(|(_, icon)| icon == found);
            inside.filter(known).collect()
        };
        for (kind, icon) in KINDS {
            let shown = drawn_with(None, Some(kind));
            assert_eq!(icons_of(&shown, 1), [icon], "{kind:?}");
            assert_eq!(
                icons_of(&shown, 0),
                [],
                "an observer only looks: where it runs says nothing of the gossip"
            );
        }
        assert_eq!(
            icons_of(&drawn_with(None, None), 1),
            [],
            "an unknown kind takes no cell of a card"
        );
    }

    #[test]
    fn the_title_has_the_icon_of_the_visibility_on_every_computer() {
        let cases = [
            (Some(Place::Local), '\u{f0379}'),
            (Some(Place::Network), '\u{f0317}'),
            (Some(Place::Internet), '\u{f01e7}'),
            (None, CHAT),
        ];
        let kinds = KINDS.iter().map(|&(kind, _)| Some(kind)).chain([None]);
        for kind in kinds {
            for (visibility, icon) in cases {
                let shown = drawn_with(None, kind);
                let mut topology = (*shown.topology.get()).clone();
                topology.visibility = visibility;
                put(&shown, topology);
                let title = frame(&shown, (150, 60)).swap_remove(0);
                let wanted = format!("{icon} #misty-harbor");
                assert!(title.contains(&wanted), "{visibility:?} {kind:?}: {title}");
            }
        }
    }

    #[test]
    fn a_change_of_place_redraws_the_box_and_moves_no_card() {
        let size = (150, 60);
        let shown = shown_at(60);
        let base = mock::at(60, 9);
        shown.set_selected(Some(1));
        let mut seen = Vec::new();
        for place in [None, Some(Place::Local), Some(Place::Internet)] {
            let mut topology = base.clone();
            for link in &mut topology.links {
                link.place = place;
            }
            put(&shown, topology);
            seen.push((places(&shown, size), frame(&shown, size)));
        }
        let drawn = |word: &str| -> Vec<bool> {
            let has_word = |rows: &[String]| rows.iter().any(|row| row.contains(word));
            seen.iter().map(|(_, rows)| has_word(rows)).collect()
        };
        assert_eq!(
            drawn("local│"),
            [false, true, false],
            "the box is drawn again, with what holds now"
        );
        assert_eq!(
            drawn("internet│"),
            [false, false, true],
            "and nothing of the place before stays"
        );
        for (cards, _) in &seen {
            assert_eq!(
                cards, &seen[0].0,
                "the room of a box is there from the start"
            );
        }
    }

    #[test]
    fn a_line_stays_when_the_snapshot_lists_the_peers_in_another_order() {
        let size = (150, 60);
        let shown = shown_at(60);
        let lines = |of: &Shown| {
            let scene = of.scene(size);
            let mut lines: Vec<Vec<(i32, i32)>> = scene
                .layout
                .routes
                .iter()
                .map(|route| route.points.clone())
                .collect();
            lines.sort();
            lines
        };
        let before = lines(&shown);
        put(&shown, reversed(&mock::at(60, 9)));
        assert_eq!(
            lines(&shown),
            before,
            "a line is routed by the keys of its ends"
        );
    }

    #[test]
    fn a_join_and_a_leave_keep_the_order_of_the_others() {
        let size = (150, 60);
        let shown = shown_at(60);
        let before = line_keys(&shown, size);
        let base = mock::at(60, 9);

        let mut left = base.clone();
        let gone = left.peers.remove(2).key;
        left.links.clear();
        left.tasks.clear();
        left.log.clear();
        put(&shown, left.clone());
        let rest: Vec<String> = before.iter().filter(|key| **key != gone).cloned().collect();
        assert_eq!(line_keys(&shown, size), rest, "one left");

        let mut newcomer = base.peers[2].clone();
        "newcomer".clone_into(&mut newcomer.key);
        left.peers.insert(1, newcomer);
        put(&shown, left);
        let mut after = line_keys(&shown, size);
        after.retain(|key| key != "newcomer");
        assert_eq!(after, rest, "one came");
    }

    #[test]
    fn a_new_width_places_the_cards_anew() {
        let shown = shown_at(60);
        let wide = places(&shown, (150, 60));
        let narrow = places(&shown, (60, 60));
        assert_ne!(wide, narrow, "the cards are placed for the width");
        assert!(
            narrow.values().all(|(left, _, width)| left + width <= 56),
            "no card leaves the narrow window"
        );
        assert_eq!(places(&shown, (150, 60)), wide, "and back");
    }

    #[test]
    fn the_title_counts_agents_and_no_observer() {
        let size = (150, 60);
        let shown = shown_at(60);
        let mut told = mock::at(60, 3);
        told.peers[1].is_observer = true;
        told.peers[2].quiet = Some(90);
        let title = format!("#{} 1", told.gossip);
        put(&shown, told);
        let drawn = frame(&shown, size).join("\n");
        assert!(drawn.contains(&title), "the quiet agent alone: {drawn}");
    }

    #[test]
    fn another_observer_shows_as_one_and_not_as_an_agent() {
        let size = (150, 60);
        let shown = shown_at(60);
        let mut told = mock::at(60, 3);
        told.peers[1].is_observer = true;
        told.peers[1].harness = Some("a harness".to_owned());
        put(&shown, told);
        let drawn = frame(&shown, size).join("\n");
        assert_eq!(
            drawn.matches("\u{f0208} observer").count(),
            2,
            "the viewer and the other one: {drawn}"
        );
        assert!(!drawn.contains("a harness"), "it runs none: {drawn}");
    }

    #[test]
    fn a_harness_or_a_model_that_comes_late_is_read_and_moves_nothing() {
        let size = (150, 60);
        let shown = shown_at(60);
        let mut early = mock::at(60, 3);
        for peer in &mut early.peers {
            peer.harness = None;
            peer.model = None;
        }
        put(&shown, early);
        let before = places(&shown, size);
        let mut told = mock::at(60, 3);
        told.peers[1].model = Some("a model with a long name".to_owned());
        put(&shown, told.clone());
        assert_eq!(places(&shown, size), before, "its card had the room");
        let drawn = frame(&shown, size).join("\n");
        assert!(
            drawn.contains("a model with"),
            "a room that stays empty would hide the late detail: {drawn}"
        );
    }

    /// A source that keeps what the screen asks to see, and fails as a test says.
    #[derive(Default)]
    struct Panes {
        asked: Rc<RefCell<Vec<Pane>>>,
        failure: Rc<Cell<Option<&'static str>>>,
    }

    impl Source for Panes {
        fn poll(&mut self) -> Option<Topology> {
            None
        }

        fn open_pane(&mut self, pane: Pane) {
            self.asked.borrow_mut().push(pane);
        }

        fn pane_failure(&mut self) -> Option<&'static str> {
            self.failure.take()
        }
    }

    /// The column and the row on the screen of a cell of the graph.
    fn on_screen(shown: &Shown, (column, row): (i32, i32), size: Size) -> (usize, usize) {
        let offset = shown.scene(size).offset;
        let at = |cell: i32| usize::try_from(cell).expect("the cell is in the window");
        (at(column + 2), at(row - offset + 2))
    }

    fn card_of(shown: &Shown, size: Size, peer: usize) -> Card {
        let scene = shown.scene(size);
        let mut cards = scene.layout.cards.into_iter();
        cards
            .find(|card| card.peer == peer)
            .expect("each peer of the mock is placed")
    }

    #[test]
    fn a_tap_near_the_icon_opens_the_pane_and_one_farther_selects() {
        for width in [60, 80, 120, 200] {
            let size = (width, 200);
            let source = Panes::default();
            let asked = Rc::clone(&source.asked);
            let shown = Shown::new(mock::at(60, 9), source);
            let topology = mock::at(60, 9);
            let card = card_of(&shown, size, 1);
            let icon = on_screen(&shown, card.pane_cell(), size);
            let row: Vec<char> = frame(&shown, size)[icon.1].chars().collect();
            assert_eq!(row[icon.0], '\u{f03cc}', "the icon is where a click counts");
            assert_eq!(row[icon.0 + 1], ' ', "the padding stays");
            click(&shown, icon, size);
            let pane = topology.peers[1]
                .pane
                .expect("the mock gives every other agent one");
            assert_eq!(*asked.borrow(), [pane], "the pane of that card at {width}");
            assert_eq!(selected_peer(&shown), None, "it asks for the pane instead");
            for beside in [(icon.0 - 8, icon.1), (icon.0, icon.1 + 2)] {
                shown.selected.set(None);
                click(&shown, beside, size);
                assert_eq!(shown.scene(size).selected, Some(1), "the rest of the card");
            }
            assert_eq!(asked.borrow().len(), 1, "no other click asks");
        }
    }

    #[test]
    fn a_tap_means_the_pane_in_the_top_right_corner_of_a_card_and_1_cell_around_it() {
        let card = |width| Card {
            peer: 1,
            left: 10,
            top: 5,
            width,
            height: 6,
        };
        // The width of a card, and the first column of its corner: 6 columns, or half of it.
        for (width, first) in [(20, 24), (12, 16), (11, 16), (8, 14), (6, 13)] {
            assert_corner(&card(width), first);
        }
    }

    /// Each cell around `card`, whose corner starts in the column `first`.
    fn assert_corner(card: &Card, first: i32) {
        let (right, width) = (card.left + card.width, card.width);
        let cells = (0..40).flat_map(|column| (0..15).map(move |row| (column, row)));
        for at @ (column, row) in cells {
            let inside = (first..right).contains(&column) && (5..8).contains(&row);
            let near = (first..=right).contains(&column) && (4..8).contains(&row);
            assert_eq!(card.is_pane_corner(at), inside, "{width} wide, {at:?}");
            assert_eq!(card.is_near_pane_corner(at), near, "{width} wide, {at:?}");
        }
    }

    fn links_of(topology: &Topology, peer: usize) -> BTreeSet<usize> {
        let links = topology.links.iter().enumerate();
        let own = links.filter(|(_, link)| link.ends.0 == peer || link.ends.1 == peer);
        own.map(|(index, _)| index).collect()
    }

    /// Each card of `shown` that has a pane to open, with that pane.
    fn with_panes(shown: &Shown, size: Size) -> Vec<(Card, Pane)> {
        let scene = shown.scene(size);
        let cards = scene.layout.cards.iter();
        let paned = cards.filter_map(|card| {
            let pane = scene.topology.peers[card.peer].open_pane()?;
            Some((card.clone(), pane))
        });
        paned.collect()
    }

    #[test]
    fn a_cell_beside_a_card_is_not_its_own_when_a_card_or_a_name_has_it() {
        let size = (150, 200);
        let shown = shown_at(60);
        shown.select(size, 1);
        let mut scene = shown.scene(size);
        let links = links_of(&scene.topology, 1);
        // A name is placed around the cards, so a card is moved until the cell above its
        // corner lies on a name, as the names are with that card in place.
        let mut places = (1..60).flat_map(|top| (0..130).map(move |left| (left, top)));
        let below = places
            .find_map(|(left, top)| {
                let card = Card {
                    peer: 2,
                    left,
                    top,
                    width: 20,
                    height: 6,
                };
                scene.layout.cards = vec![card.clone()];
                let cell = (left + 19, top - 1);
                scene.names = scene.layout.boxes(&scene.topology, &links);
                let is_named = scene.names.iter().any(|(at, label)| {
                    let link = &scene.topology.links[scene.layout.routes[*at].link];
                    label_columns(link, label).contains(&cell.0)
                        && label_rows(link, label).contains(&cell.1)
                });
                is_named.then_some(card)
            })
            .expect("the search covers more places than the graph is big");
        let (column, row) = (below.left + 19, below.top - 1);
        assert_eq!(
            scene.card_for_pane((column, row)),
            None,
            "a drawn name is no free cell"
        );
        scene.selected = None;
        scene.names.clear();
        assert_eq!(
            scene.card_for_pane((column, row)),
            Some(&below),
            "no name is drawn with no peer selected"
        );
        // Another card there has the cell, in its corner or not.
        let above = Card {
            peer: 3,
            left: below.left + 10,
            top: row - 5,
            width: 20,
            height: 6,
        };
        scene.layout.cards.push(above.clone());
        assert_eq!(scene.card_for_pane((column, row)), None, "its lower left");
        let beside = Card {
            left: below.left + below.width,
            top: below.top,
            ..above
        };
        scene.layout.cards = vec![below.clone(), beside];
        let right_of_it = (below.left + below.width, below.top);
        assert_eq!(scene.card_for_pane(right_of_it), None, "the next card");
        scene.layout.cards.truncate(1);
        assert_eq!(scene.card_for_pane(right_of_it), Some(&below), "free");
    }

    #[test]
    fn each_card_takes_a_tap_in_the_row_above_it_and_the_column_right_of_it() {
        for width in [60, 80, 120, 200] {
            let size = (width, 200);
            let source = Panes::default();
            let asked = Rc::clone(&source.asked);
            let shown = Shown::new(mock::at(60, 9), source);
            let taps = with_panes(&shown, size)
                .into_iter()
                .flat_map(|(card, pane)| {
                    let above = (card.left + card.width - 1, card.top - 1);
                    let beside = (card.left + card.width, card.top);
                    [(above, pane), (beside, pane)]
                });
            let scene = shown.scene(size);
            for (cell, pane) in taps.filter(|(cell, _)| scene.card_at(*cell).is_none()) {
                asked.borrow_mut().clear();
                click(&shown, on_screen(&shown, cell, size), size);
                assert_eq!(*asked.borrow(), [pane], "{width} wide, {cell:?}");
            }
        }
    }

    #[test]
    fn a_card_at_the_right_edge_takes_a_tap_in_the_column_beside_it() {
        let mut at_the_edge = 0;
        for width in 24..=76 {
            let size = (width, 200);
            let source = Panes::default();
            let asked = Rc::clone(&source.asked);
            let shown = Shown::new(mock::at(60, 9), source);
            let columns = window(size, None).0;
            let mut paned = with_panes(&shown, size);
            paned.retain(|(card, _)| card.left + card.width == columns);
            for (card, pane) in paned {
                at_the_edge += 1;
                asked.borrow_mut().clear();
                click(&shown, on_screen(&shown, (columns, card.top), size), size);
                assert_eq!(*asked.borrow(), [pane], "{width} wide: {card:?}");
            }
        }
        assert!(at_the_edge > 0, "no width of the range has such a card");
    }

    /// A press at `from`, a move to `to` with the button down, and the release there.
    fn swipe(shown: &Shown, from: (usize, usize), to: (usize, usize), size: Size) {
        for (kind, (column, row)) in [
            (MouseEventKind::Down(MouseButton::Left), from),
            (MouseEventKind::Drag(MouseButton::Left), to),
            (MouseEventKind::Up(MouseButton::Left), to),
        ] {
            let mouse = MouseEvent {
                kind,
                column: u16::try_from(column).expect("the screen of a test is small"),
                row: u16::try_from(row).expect("the screen of a test is small"),
                modifiers: KeyModifiers::NONE,
            };
            assert!(
                on_event(shown, &Event::Mouse(mouse), size).is_continue(),
                "the mouse never quits: {mouse:?}"
            );
        }
    }

    #[test]
    fn a_tap_that_moves_by_a_cell_is_a_click_and_by_2_it_is_not() {
        let size = (150, 30);
        let source = Panes::default();
        let asked = Rc::clone(&source.asked);
        let shown = Shown::new(mock::at(60, 9), source);
        let (card, _) = with_panes(&shown, size).swap_remove(0);
        shown.scroll(size, card.top - 6);
        let top = shown.view(size).0;
        assert!(top > 2, "the graph has to have rows to scroll back to");
        let (column, row) = on_screen(&shown, card.pane_cell(), size);
        for to in [(column + 1, row), (column - 1, row + 1), (column, row - 1)] {
            asked.borrow_mut().clear();
            swipe(&shown, (column, row), to, size);
            assert_eq!(asked.borrow().len(), 1, "a finger moved to {to:?}");
            assert_eq!(shown.view(size).0, top, "and nothing scrolled");
        }
        for (to, scrolled) in [((column + 2, row), 0), ((column, row + 2), -2)] {
            shown.scroll(size, top - shown.view(size).0);
            asked.borrow_mut().clear();
            swipe(&shown, (column, row), to, size);
            assert!(asked.borrow().is_empty(), "a drag to {to:?} is no click");
            assert_eq!(
                shown.view(size).0,
                top + scrolled,
                "the row under the finger stays: {to:?}"
            );
        }
    }

    #[test]
    fn a_peer_with_no_pane_and_an_observer_have_no_icon() {
        let size = (150, 200);
        let mut topology = mock::at(60, 3);
        for peer in &mut topology.peers {
            peer.pane = None;
        }
        topology.peers[1].pane = Pane::parse("block:00000000-0000-7000-8000-000000000001");
        topology.peers[1].is_observer = true;
        let source = Panes::default();
        let asked = Rc::clone(&source.asked);
        let shown = Shown::new(topology, source);
        let drawn = frame(&shown, size).join("\n");
        assert!(!drawn.contains('\u{f03cc}'), "no pane to offer: {drawn}");
        for peer in [1, 2] {
            let cell = card_of(&shown, size, peer).pane_cell();
            click(&shown, on_screen(&shown, cell, size), size);
            assert_eq!(
                shown.scene(size).selected,
                Some(peer),
                "the cell is the card's"
            );
            let footer = footer_of(&shown, size);
            assert!(!footer.contains("o: open pane"), "{footer}");
            let pressed = press(&shown, KeyCode::Char('o'), size);
            assert!(pressed.is_continue(), "the key never quits");
        }
        assert!(asked.borrow().is_empty(), "nothing was asked");
    }

    #[test]
    fn o_opens_the_pane_of_the_selected_peer_and_the_footer_says_so_only_then() {
        let size = (150, 60);
        let source = Panes::default();
        let asked = Rc::clone(&source.asked);
        let shown = Shown::new(mock::at(60, 3), source);
        assert!(
            !footer_of(&shown, size).contains("open pane"),
            "none selected"
        );
        let pressed = press(&shown, KeyCode::Char('o'), size);
        assert!(pressed.is_continue(), "the key never quits");
        assert!(asked.borrow().is_empty(), "o alone has nothing to act on");
        shown.select(size, 1);
        let footer = footer_of(&shown, size);
        assert!(footer.contains("o: open pane"), "{footer}");
        let on_selected = press(&shown, KeyCode::Char('o'), size);
        assert!(on_selected.is_continue(), "the key never quits");
        assert_eq!(asked.borrow().len(), 1, "1 key press, 1 request");
        assert_eq!(shown.scene(size).selected, Some(1), "it stays selected");
    }

    #[test]
    fn why_a_pane_did_not_show_is_on_the_last_row_until_a_key() {
        let size = (150, 60);
        let source = Panes::default();
        let failure = Rc::clone(&source.failure);
        let shown = Shown::new(mock::at(60, 3), source);
        let keys = footer_of(&shown, size);
        failure.set(Some("the pane is in another rex session"));
        shown.tick();
        shown.tick();
        let footer = footer_of(&shown, size);
        assert_eq!(footer, "the pane is in another rex session", "it stays");
        let pressed = press(&shown, KeyCode::Char('j'), size);
        assert!(pressed.is_continue(), "the key never quits");
        assert_eq!(footer_of(&shown, size), keys, "a key takes it away");
    }

    #[test]
    fn a_tap_takes_away_why_a_pane_did_not_show() {
        let size = (150, 60);
        let source = Panes::default();
        let failure = Rc::clone(&source.failure);
        let shown = Shown::new(mock::at(60, 3), source);
        let keys = footer_of(&shown, size);
        failure.set(Some("rex could not switch to that session"));
        shown.tick();
        assert_ne!(footer_of(&shown, size), keys, "the reason is up");
        // The padding of the box: no card is there.
        click(&shown, (1, 1), size);
        assert_eq!(
            footer_of(&shown, size),
            keys,
            "a phone has no key to dismiss it with"
        );
    }

    /// The mock with a card of each shape: both lines, one of them, and none.
    fn mixed() -> Topology {
        let mut topology = mock::at(60, 9);
        topology.tasks.clear();
        for (index, peer) in topology.peers.iter_mut().enumerate().skip(1) {
            peer.harness = (index % 2 == 0).then(|| "a harness".to_owned());
            peer.model = (index % 4 < 2).then(|| "a model".to_owned());
        }
        topology
    }

    /// A line that ends at the card of `peer` ends right above or below it.
    fn assert_on_border(layout: &Layout, peer: usize, row: i32) {
        let mut cards = layout.cards.iter();
        let card = cards
            .find(|card| card.peer == peer)
            .expect("a line starts at a placed peer");
        assert!(
            row == card.top - 1 || row == card.top + card.height,
            "a line stops short of the border at row {row}: {card:?}"
        );
    }

    #[test]
    fn the_cards_of_the_mock_show_their_harness_and_model_whole() {
        let size = (150, 200);
        let shown = shown_at(60);
        let told = shown.scene(size).topology;
        let told = told.peers.iter().filter_map(|peer| peer.model.as_deref());
        let models: Vec<&str> = told.collect();
        assert!(
            models.contains(&"Claude Sonnet 5.6"),
            "a screen with no maker in the gossip proves nothing: {models:?}"
        );
        let drawn = frame(&shown, size).join("\n");
        for whole in ["Claude Code", "Sonnet 5.6", "Opus 5.6", "Haiku 5.5"] {
            assert!(drawn.contains(whole), "{whole}: {drawn}");
        }
        for model in ["Claude Sonnet", "Claude Opus", "Claude Haiku"] {
            assert!(!drawn.contains(model), "{model}: {drawn}");
        }
    }

    #[test]
    fn a_card_keeps_a_row_for_a_harness_and_a_model_with_no_dash() {
        let size = (150, 200);
        let mut topology = mixed();
        // A ping of its own, so that a dash can only stand for a harness or a model.
        for peer in &mut topology.peers {
            peer.ping = Some(3);
        }
        let shown = shown_at(60);
        put(&shown, topology.clone());
        let drawn = frame(&shown, size).join("\n");
        for icon in ["\u{f018d} –", "\u{f01a7} –"] {
            assert!(
                !drawn.contains(icon),
                "nothing to say leaves the row empty: {drawn}"
            );
        }
        for width in [60, 80, 120, 200] {
            let layout = Layout::new(&topology, width);
            for card in layout.cards.iter().filter(|card| card.peer != 0) {
                // The borders, the nickname, the harness, the model and the ping.
                assert_eq!(card.height, 6, "{card:?}");
            }
            for route in &layout.routes {
                let last = route.points[route.points.len() - 1];
                assert_touches(&layout, route, (route.ends.0, route.points[0]), width);
                assert_touches(&layout, route, (route.ends.1, last), width);
                assert_on_border(&layout, route.ends.0, route.points[0].1);
                assert_on_border(&layout, route.ends.1, last.1);
            }
        }
    }

    #[test]
    fn a_harness_or_a_model_that_goes_and_comes_back_moves_nothing() {
        let size = (150, 200);
        let shown = shown_at(60);
        let told = mock::at(60, 3);
        put(&shown, told.clone());
        let before = places(&shown, size);
        let mut bare = told.clone();
        for peer in &mut bare.peers {
            peer.harness = None;
        }
        bare.peers[1].model = None;
        put(&shown, bare);
        assert_eq!(
            places(&shown, size),
            before,
            "an empty room is as large as a full one"
        );
        put(&shown, told);
        assert_eq!(places(&shown, size), before, "it is no news");
    }

    /// A gossip of `size` peers, each with a link to each other one.
    fn full_mesh(size: usize, is_wide: bool, paths: &[Path]) -> Topology {
        let mut topology = mock::at(60, 9);
        topology.peers.truncate(size);
        for peer in &mut topology.peers[1..] {
            let text = is_wide.then(|| "a model with a long name".to_owned());
            peer.harness.clone_from(&text);
            peer.model = text;
            peer.pane = None;
        }
        let ends = (0..size).flat_map(|one| (one + 1..size).map(move |two| (one, two)));
        topology.links = ends
            .zip(paths.iter().cycle())
            .map(|(ends, path)| Link {
                ends,
                path: *path,
                place: None,
                sender: None,
            })
            .collect();
        topology.tasks.clear();
        topology.log.clear();
        topology
    }

    /// The links of `mesh` with no line, on the cards that were placed for it, or before its
    /// links came when `is_late`.
    fn undrawn_links(mesh: &Topology, width: i32, is_late: bool) -> usize {
        let mut first = mesh.clone();
        if is_late {
            first.links.clear();
        }
        let mut placement = None;
        let before = Layout::placed(&mut placement, &first, width).cards;
        let layout = Layout::placed(&mut placement, mesh, width);
        assert_only_rows_grow(&before, &layout.cards);
        layout.undrawn
    }

    /// The cards of `after` are those of `before`, each at its row or lower.
    fn assert_only_rows_grow(before: &[Card], after: &[Card]) {
        assert_eq!(before.len(), after.len(), "the same cards");
        for (old, new) in before.iter().zip(after) {
            let top = new.top;
            assert_eq!(
                Card { top, ..old.clone() },
                *new,
                "the column and the order stay"
            );
            assert!(top >= old.top, "a card went up: {old:?} {new:?}");
        }
    }

    /// A task makes its card one row higher.
    fn without_height(cards: &[Card]) -> Vec<Card> {
        let cards = cards.iter().map(|card| Card {
            height: 0,
            ..card.clone()
        });
        cards.collect()
    }

    #[test]
    fn the_cards_of_the_mock_only_go_down_between_joins() {
        for width in [60, 80, 120, 200] {
            let mut placement = None;
            let mut before: Option<(BTreeSet<String>, Vec<Card>)> = None;
            for step in 0..60 {
                let topology = mock::at(step, 9);
                let keys = topology.peers.iter().map(|peer| peer.key.clone());
                let keys: BTreeSet<String> = keys.collect();
                let cards = Layout::placed(&mut placement, &topology, width).cards;
                let same = before.as_ref().filter(|(of, _)| *of == keys);
                let old = same.map_or(cards.as_slice(), |(_, old)| old.as_slice());
                assert_only_rows_grow(&without_height(old), &without_height(&cards));
                before = Some((keys, cards));
            }
        }
    }

    #[test]
    fn a_link_that_flaps_moves_the_cards_one_time_at_most() {
        for width in [60, 80, 120, 200] {
            let whole = mock::at(60, 9);
            for gone in 0..whole.links.len() {
                assert_flap_moves_nothing(&whole, gone, width);
            }
        }
    }

    /// The link `gone` of `whole` comes, then goes and comes 10 times.
    fn assert_flap_moves_nothing(whole: &Topology, gone: usize, width: i32) {
        let mut without = whole.clone();
        without.links.remove(gone);
        let mut placement = None;
        Layout::placed(&mut placement, &without, width);
        let first = Layout::placed(&mut placement, whole, width);
        for _ in 0..10 {
            let lost = Layout::placed(&mut placement, &without, width);
            let back = Layout::placed(&mut placement, whole, width);
            assert_same_places(&first, (&lost, &back));
        }
    }

    /// A link that was lost and is back moves nothing.
    fn assert_same_places(first: &Layout, (lost, back): (&Layout, &Layout)) {
        assert_eq!(lost.cards, first.cards, "a lost link moves no card");
        assert_eq!(back.cards, first.cards, "a link that is back moves no card");
        let points = |layout: &Layout| {
            let routes = layout.routes.iter().map(|route| route.points.clone());
            let points: Vec<_> = routes.collect();
            points
        };
        assert_eq!(points(back), points(first), "a line has its old way");
    }

    /// The full meshes of 2 to 8 peers that miss a line, when the links are there as the cards
    /// are placed, and when they come later.
    fn undrawn_meshes(paths: &[Path]) -> Vec<(usize, i32, bool, bool, usize)> {
        let mut missing = Vec::new();
        let sizes = (2..=8).flat_map(|size| [60, 80, 120, 200].map(|width| (size, width)));
        let cases = sizes.flat_map(|(size, width)| {
            [(false, false), (false, true), (true, false), (true, true)]
                .map(|(is_wide, is_late)| (size, width, is_wide, is_late))
        });
        for (size, width, is_wide, is_late) in cases {
            let mesh = full_mesh(size, is_wide, paths);
            let undrawn = undrawn_links(&mesh, width, is_late);
            if undrawn > 0 {
                missing.push((size, width, is_wide, is_late, undrawn));
            }
        }
        missing
    }

    #[test]
    fn a_full_mesh_is_drawn_whole() {
        for path in [Path::Udp, Path::Relay, Path::Webrtc, Path::Multihop] {
            assert_eq!(undrawn_meshes(&[path]), [], "{path:?}");
        }
    }

    #[test]
    fn a_full_mesh_of_several_paths_is_drawn_whole() {
        assert_eq!(
            undrawn_meshes(&[Path::Udp, Path::Relay, Path::Multihop]),
            [],
            "each path of a peer has its own line"
        );
    }

    #[test]
    fn a_task_makes_only_the_bottom_of_its_card_and_the_ends_of_its_lines_move() {
        let fixed = mock::at(60, 9);
        for width in [60, 80, 120, 200] {
            let mut placement = None;
            let mut idle = fixed.clone();
            idle.tasks.clear();
            let idle = Layout::placed(&mut placement, &idle, width);
            for step in 60..120 {
                let mut topology = fixed.clone();
                topology.tasks = mock::at(step, 9).tasks;
                let layout = Layout::placed(&mut placement, &topology, width);
                assert_grown_by_tasks(&topology, (&idle, &layout));
            }
        }
    }

    /// `layout` is `idle` with one more row for each card with a task, and the lines go to the
    /// border of each card.
    fn assert_grown_by_tasks(topology: &Topology, (idle, layout): (&Layout, &Layout)) {
        let grows = |peer: usize| i32::from(topology.progress(peer).is_some());
        for (card, before) in layout.cards.iter().zip(&idle.cards) {
            let expected = Card {
                height: before.height + grows(card.peer),
                ..before.clone()
            };
            assert_eq!(
                *card, expected,
                "only the height of a card follows its task"
            );
        }
        for (route, before) in layout.routes.iter().zip(&idle.routes) {
            assert_eq!(columns_of(route), columns_of(before), "each lane stays");
            let last = route.points[route.points.len() - 1];
            assert_touches(layout, route, (route.ends.0, route.points[0]), i32::MAX);
            assert_touches(layout, route, (route.ends.1, last), i32::MAX);
        }
    }

    fn columns_of(route: &Route) -> Vec<i32> {
        route.points.iter().map(|(column, _)| *column).collect()
    }
}
