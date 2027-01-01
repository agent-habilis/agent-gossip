use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::{Range, RangeInclusive};

use visage_tui::tui::width;

use crate::topology::{Computer, Link, Peer, Topology};
use crate::widgets::{BOX_ROWS, BOX_SIDES};

/// The border and one empty column, at both sides of a card.
pub(crate) const CARD_SIDES: i32 = 4;
/// The icon before each text, and a space.
const ICON: i32 = 2;
/// The columns of the longest ping or time of silence of a card, such as `quiet 99h`.
const STATUS_WIDTH: usize = 9;
/// The columns of the text in a card. The low end is for the status and the progress, which
/// change all the time and must not move the cards. A longer text than the high end is cut.
const CARD_TEXT: (i32, i32) = (10, 26);
/// Two borders, the nickname, the status and the progress of the open tasks: the card of an agent
/// that tells no harness and no model.
const BARE_HEIGHT: i32 = 5;
/// Two borders, the nickname and `observer`. The observer is alone on its line.
const OBSERVER_HEIGHT: i32 = 4;
/// The columns between two cards. Three lines with a free column at each side go through it.
const GAP: i32 = 7;
/// The columns that a side lane of the window takes.
const LANE: i32 = 2;
/// How often to route the links, each time in another order.
const TRIES: usize = 4;
/// The cost of a box on the line of another box. It is above all the other costs together.
const ON_A_NAMED_LINE: u8 = 16;
/// The rows under the sideways lines of a channel that a line goes through: a name box, and a
/// row of its line at each side.
const BOX_GAP: i32 = BOX_ROWS + 2;
/// The columns of a card that a tap for its pane may hit.
const PANE_CORNER: i32 = 6;
pub(crate) type Point = (i32, i32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Card {
    pub peer: usize,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Card {
    fn center(&self) -> i32 {
        self.left + self.width / 2
    }

    /// The cell of the icon of the pane: the last one of the row of the nickname, before the
    /// padding and the border.
    #[cfg(test)]
    pub(crate) fn pane_cell(&self) -> Point {
        (self.left + self.width - 3, self.top + 1)
    }

    /// Whether a tap on `(column, row)` means the icon of the pane. A finger covers several cells,
    /// so it is the top right corner of the card: 6 columns, or half of a narrow card, by 3 rows.
    pub(crate) fn is_pane_corner(&self, (column, row): Point) -> bool {
        let right = self.left + self.width;
        let width = PANE_CORNER.min(self.width / 2);
        (right - width..right).contains(&column) && (self.top..self.top + 3).contains(&row)
    }

    /// [`Self::is_pane_corner`] with 1 more row above and 1 more column at the right, for the
    /// cells there that hold no other thing.
    pub(crate) fn is_near_pane_corner(&self, (column, row): Point) -> bool {
        let inside = (column.min(self.left + self.width - 1), row.max(self.top));
        column <= self.left + self.width && row >= self.top - 1 && self.is_pane_corner(inside)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Route {
    /// From the end that is higher on the screen to the other one.
    pub points: Vec<Point>,
    pub ends: (usize, usize),
    /// The index in [`Topology::links`].
    pub link: usize,
}

/// Where the box of a name is: the cell of its line that it is on, and its left side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Label {
    pub column: i32,
    pub row: i32,
    pub left: i32,
    /// On a segment that goes sideways, so the line joins the box at its sides.
    pub is_flat: bool,
}

/// One order of the boxes: where they went, and the routes that found no place or only one on
/// a named line.
#[derive(Default)]
struct Try {
    boxes: Vec<(usize, Label)>,
    lost: BTreeSet<usize>,
    covering: BTreeSet<usize>,
}

impl Try {
    /// Where the route `at` comes in the next order.
    fn turn(&self, at: usize) -> (bool, bool) {
        (!self.lost.contains(&at), !self.covering.contains(&at))
    }
}

/// The routes that get a name box, and the link of each route.
#[derive(Clone, Copy)]
struct Boxing<'selection> {
    links: &'selection [Link],
    named: &'selection BTreeSet<usize>,
}

/// Where the cards and the lines go. It is never wider than the window.
#[derive(Debug, Clone, Default)]
pub(crate) struct Layout {
    pub cards: Vec<Card>,
    pub routes: Vec<Route>,
    /// The links with no free lane.
    pub undrawn: usize,
    /// The row under the last card or line. Links move it, so it limits a scroll and places
    /// nothing.
    pub height: i32,
    /// The rows that are kept for the cards and their channels, with a line there or not. The
    /// graph is centred by this, so that no card moves when a link does.
    pub reserved: i32,
    width: i32,
}

impl Route {
    /// The places for the name on each segment, the ones near its last end first. The line can
    /// join a box at any column inside it, so a box on a segment that goes down also slides
    /// sideways, the middle first.
    fn places(&self, link: &Link) -> Vec<Label> {
        let length = i32::try_from(box_length(link)).unwrap_or(0);
        let below = i32::from(link.place.is_some());
        let middle = length / 2;
        let mut places = Vec::new();
        for pair in self.points.windows(2).rev() {
            let [from, to] = [pair[0], pair[1]];
            let is_to_the_end = to.0 + to.1 >= from.0 + from.1;
            if from.1 == to.1 {
                // The corners stay out of the box.
                let (first, last) = (from.0.min(to.0) + 1, from.0.max(to.0) - 1);
                let lefts = ordered((first, last - length + 1), is_to_the_end);
                places.extend(lefts.into_iter().map(|left| Label {
                    column: left + middle,
                    row: from.1,
                    left,
                    is_flat: true,
                }));
            } else {
                // A corner stays a row out of the box, and an end at a card can be in it.
                let (top, bottom) = (from.1.min(to.1), from.1.max(to.1));
                let first = top + 2 - i32::from(self.is_end((from.0, top)));
                let last = bottom - 2 - below + i32::from(self.is_end((from.0, bottom)));
                let mut lefts: Vec<i32> = (from.0 - length + 2..from.0).collect();
                lefts.sort_by_key(|left| (left - (from.0 - middle)).abs());
                let rows = ordered((first, last), is_to_the_end).into_iter();
                places.extend(rows.flat_map(|row| slid(&lefts, (from.0, row))));
            }
        }
        places
    }

    /// Whether it has a corner or an end under the box of `columns` at `label`, or runs along
    /// the line of that box.
    fn is_under(&self, columns: &Range<i32>, rows: RangeInclusive<i32>, label: Label) -> bool {
        let mut points = self.points.iter();
        let has_corner = points.any(|(column, row)| columns.contains(column) && rows.contains(row));
        let joint = label.column..label.column + 1;
        let is_along = if label.is_flat {
            self.covers(columns, label.row)
        } else {
            { rows }.any(|row| self.covers(&joint, row))
        };
        has_corner || is_along
    }

    /// Whether it starts or stops at `point`, by a card.
    fn is_end(&self, point: Point) -> bool {
        self.points.first() == Some(&point) || self.points.last() == Some(&point)
    }

    /// Whether it goes through one of `columns` in `row`.
    pub(crate) fn covers(&self, columns: &Range<i32>, row: i32) -> bool {
        self.points.windows(2).any(|pair| {
            let (from, to) = (pair[0].min(pair[1]), pair[0].max(pair[1]));
            from.0 < columns.end
                && to.0 >= columns.start
                && from.1.min(to.1) <= row
                && from.1.max(to.1) >= row
        })
    }

    /// Takes the end at `peer` one row up, from the row `below` its card.
    fn shorten(&mut self, peer: usize, below: i32) {
        let last = self.points.len() - 1;
        for (end, at) in [(self.ends.0, 0), (self.ends.1, last)] {
            if end == peer && self.points[at].1 == below {
                self.points[at].1 -= 1;
            }
        }
    }
}

impl Layout {
    /// A layout with no history, as for a screen that just opened.
    #[cfg(test)]
    pub(crate) fn new(topology: &Topology, width: i32) -> Self {
        Self::placed(&mut None, topology, width)
    }

    /// The cards where `placement` has them, which is brought up to the peers and the width
    /// first, and the lines of the links that there are.
    pub(crate) fn placed(
        placement: &mut Option<Placement>,
        topology: &Topology,
        width: i32,
    ) -> Self {
        let placement: &mut Placement = match placement.take() {
            Some(old) if old.is_of(topology, width) => placement.insert(old.follow(topology)),
            Some(_) | None => placement.insert(Placement::fresh(topology, width)),
        };
        let mut layout = placement.drawn(topology);
        layout.cut_idle_cards(topology);
        layout.end_at_the_drawing();
        layout
    }

    /// The rows that a channel keeps for lines and boxes that are not there are no part of the
    /// drawing, or a scroll would end on them.
    fn end_at_the_drawing(&mut self) {
        let cards = self.cards.iter().map(|card| card.top + card.height);
        let lines = self.routes.iter().flat_map(|route| &route.points);
        let lines = lines.map(|(_, row)| row + 1);
        self.height = cards.chain(lines).max().unwrap_or(0);
    }

    /// A name box for each route of a link in `links`, by the index of the route. It lies over
    /// the drawing: it takes no rows, and moves no card and no line.
    pub(crate) fn boxes(
        &self,
        topology: &Topology,
        links: &BTreeSet<usize>,
    ) -> Vec<(usize, Label)> {
        let shown: Vec<Link> = self
            .routes
            .iter()
            .map(|route| topology.links[route.link])
            .collect();
        let routes = self.routes.iter().enumerate();
        let named: BTreeSet<usize> = routes
            .filter(|(_, route)| links.contains(&route.link))
            .map(|(at, _)| at)
            .collect();
        let boxing = Boxing {
            links: &shown,
            named: &named,
        };
        let mut open: Vec<(usize, Vec<Label>)> = named
            .iter()
            .map(|at| (*at, self.routes[*at].places(&shown[*at])))
            .collect();
        // The ones with the fewest places take theirs first, and the ones that found none go before
        // those in the next try.
        open.sort_by_key(|(at, places)| (places.len(), *at));
        // The boxes that are lost or on a named line go first in the next try.
        let mut best: Option<Try> = None;
        for _ in 0..TRIES {
            let tried = self.try_order(&open, boxing);
            let missed = (tried.lost.len(), tried.covering.len());
            if missed != (0, 0) {
                open.sort_by_key(|(at, _)| tried.turn(*at));
            }
            if best
                .as_ref()
                .is_none_or(|old| missed < (old.lost.len(), old.covering.len()))
            {
                best = Some(tried);
            }
            if missed == (0, 0) {
                break;
            }
        }
        best.map_or_else(Vec::new, |tried| tried.boxes)
    }

    /// The boxes when the routes of `open` take their places in this order.
    fn try_order(&self, open: &[(usize, Vec<Label>)], boxing: Boxing<'_>) -> Try {
        let mut tried = Try::default();
        for (at, places) in open {
            let Some((cost, label)) = self.best_place((*at, places), &tried.boxes, boxing) else {
                tried.lost.insert(*at);
                continue;
            };
            tried.boxes.push((*at, label));
            if cost >= ON_A_NAMED_LINE {
                tried.covering.insert(*at);
            }
        }
        tried
    }

    /// The first of `places` with the best [`Self::cost`].
    fn best_place(
        &self,
        (at, places): (usize, &[Label]),
        boxes: &[(usize, Label)],
        boxing: Boxing<'_>,
    ) -> Option<(u8, Label)> {
        let mut best: Option<(u8, Label)> = None;
        for label in places {
            let below = best.map_or(u8::MAX, |(cost, _)| cost);
            if let Some(cost) = self.cost((at, *label), boxes, boxing)
                && cost < below
            {
                best = Some((cost, *label));
            }
            if below == 0 {
                break;
            }
        }
        best
    }

    /// How much is hidden or unclear with the box of the route `at` at `label`, and `None` when it
    /// cannot go there.
    ///
    /// 0 touches no line, box or card. 1 only has lines that pass behind it, and 2 hides whose
    /// it is from a line with no box. 4 more is for a box right by a card, 8 more for one right
    /// by another box, and [`ON_A_NAMED_LINE`] more for one on the line of another box.
    fn cost(
        &self,
        (at, label): (usize, Label),
        boxes: &[(usize, Label)],
        boxing: Boxing<'_>,
    ) -> Option<u8> {
        let columns = label_columns(&boxing.links[at], &label);
        let near = columns.start - 1..columns.end + 1;
        let rows = label_rows(&boxing.links[at], &label);
        if columns.start < 0 || columns.end > self.width || *rows.start() < 0 {
            return None;
        }
        let level = boxes.iter().filter_map(|(other, theirs)| {
            let their_rows = label_rows(&boxing.links[*other], theirs);
            let is_level = their_rows.start() <= rows.end() && rows.start() <= their_rows.end();
            is_level.then(|| label_columns(&boxing.links[*other], theirs))
        });
        let mut is_beside_a_box = false;
        for theirs in level {
            if theirs.start < columns.end && columns.start < theirs.end {
                return None;
            }
            is_beside_a_box |= theirs.start < near.end && near.start < theirs.end;
        }
        let is_on_card = |margin: i32| {
            self.cards.iter().any(|card| {
                let bottom = card.top + card.height;
                let is_level = card.top <= rows.end() + margin && rows.start() - margin < bottom;
                is_level && card.left < near.end && near.start < card.left + card.width
            })
        };
        let own = &self.routes[at];
        // Its own line only goes straight through.
        let is_own_clear = if label.is_flat {
            !{ rows.clone() }.any(|row| row != label.row && own.covers(&near, row))
        } else {
            let left = near.start..label.column;
            let right = label.column + 1..near.end;
            let is_beside = |row| own.covers(&left, row) || own.covers(&right, row);
            !{ rows.clone() }.any(is_beside)
        };
        if !is_own_clear || is_on_card(0) {
            return None;
        }
        let goes_through =
            |route: &Route, span: &Range<i32>| rows.clone().any(|row| route.covers(span, row));
        let mut others: Vec<(usize, &Route)> = self.routes.iter().enumerate().collect();
        others.retain(|(other, _)| *other != at);
        let mut named = others.iter();
        let is_on_a_named_line = named
            .any(|(other, route)| boxing.named.contains(other) && goes_through(route, &columns));
        let is_crossed = others.iter().any(|(_, route)| goes_through(route, &near));
        let is_under_one = others
            .iter()
            .any(|(_, route)| route.is_under(&columns, rows.clone(), label));
        let hidden = match (is_crossed, is_under_one) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => 2,
        };
        let by_card = if is_on_card(1) { 4 } else { 0 };
        let by_box = if is_beside_a_box { 8 } else { 0 };
        let on_named = if is_on_a_named_line {
            ON_A_NAMED_LINE
        } else {
            0
        };
        Some(hidden + by_card + by_box + on_named)
    }

    /// Whether the box of the route `at` can go where it is on no line of another link of
    /// `links`, with no other box in its way.
    #[cfg(test)]
    pub(crate) fn has_place_off_named_lines(
        &self,
        topology: &Topology,
        links: &BTreeSet<usize>,
        at: usize,
    ) -> bool {
        let routes = self.routes.iter();
        let shown: Vec<Link> = routes.map(|route| topology.links[route.link]).collect();
        let numbered = self.routes.iter().enumerate();
        let named = numbered.filter(|(_, route)| links.contains(&route.link));
        let named: BTreeSet<usize> = named.map(|(other, _)| other).collect();
        let boxing = Boxing {
            links: &shown,
            named: &named,
        };
        let is_off = |label: &Label| {
            let cost = self.cost((at, *label), &[], boxing);
            cost.is_some_and(|cost| cost < ON_A_NAMED_LINE)
        };
        self.routes[at].places(&shown[at]).iter().any(is_off)
    }

    /// Takes the row for the progress off each card with no open task, and takes its lines on to
    /// the border. All that is placed and routed counts the row, so that a task moves nothing else.
    fn cut_idle_cards(&mut self, topology: &Topology) {
        // The observer is a party to no task, so its card has no such row.
        let idle = self.cards.iter_mut().filter(|card| card.peer != 0);
        for card in idle.filter(|card| topology.progress(card.peer).is_none()) {
            let below = card.top + card.height;
            card.height -= 1;
            for route in &mut self.routes {
                route.shorten(card.peer, below);
            }
        }
    }
}

/// Routes the links over `cards` until all of them are drawn, or gives the try that misses the
/// fewest.
fn best_route(topology: &Topology, cards: &[Vec<Card>], width: i32) -> Routed {
    // The order of the screen must not depend on the order of a snapshot.
    let order = links_by_key(topology);
    let mut best: Option<Routed> = None;
    // The links that found no room go first in the next try.
    let mut first = Vec::new();
    for _ in 0..TRIES {
        let routed = Router::new(cards.to_vec(), width).route(topology, (&order, &first));
        if routed.undrawn == 0 {
            return routed;
        }
        let mut failed = order.clone();
        failed.retain(|link| routed.ways.iter().all(|way| way.link != *link));
        if best.as_ref().is_none_or(|old| routed.undrawn < old.undrawn) {
            best = Some(routed);
        }
        first.retain(|link| !failed.contains(link));
        first.splice(0..0, failed);
    }
    best.unwrap_or_default()
}

/// `topology` with a link between each two of its peers.
fn full_mesh(topology: &Topology) -> Topology {
    let count = topology.peers.len();
    let ends = (0..count).flat_map(|one| (one + 1..count).map(move |two| (one, two)));
    let mut mesh = topology.clone();
    mesh.links = ends
        .map(|ends| Link {
            ends,
            // The widest name.
            path: crate::topology::Path::Multihop,
            place: Some(crate::topology::Place::Internet),
            sender: None,
        })
        .collect();
    mesh
}

/// The links by the keys of their ends.
fn links_by_key(topology: &Topology) -> Vec<usize> {
    let key = |peer: usize| topology.peers[peer].key.as_str();
    let mut order: Vec<usize> = (0..topology.links.len()).collect();
    order.sort_by_key(|index| {
        let (one, two) = topology.links[*index].ends;
        (key(one).min(key(two)), key(one).max(key(two)))
    });
    order
}

/// A card as it was placed: its width is from the texts that it had then.
#[derive(Debug, Clone)]
struct Slot {
    key: String,
    width: i32,
    is_observer: bool,
    has: Has,
}

/// What a card had room for, from the first time that it was known.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a part of a card that arrives on its own"
)]
#[derive(Debug, Clone, Copy)]
struct Has {
    harness: bool,
    model: bool,
    pane: bool,
    computer: bool,
}

impl Slot {
    fn new(topology: &Topology, peer: usize) -> Self {
        let told = &topology.peers[peer];
        let computer = shown_computer(told).is_some();
        Self {
            key: told.key.clone(),
            width: card_width(topology, peer),
            is_observer: told.is_observer,
            has: Has {
                harness: told.harness.is_some(),
                model: told.model.is_some(),
                pane: told.open_pane().is_some(),
                computer,
            },
        }
    }

    /// Takes `now` when it knows a role, a harness, a model or a pane that had not arrived, and tells
    /// whether it did. What had arrived keeps its room, so that it lays out the graph one time.
    fn read_first(&mut self, now: Self) -> bool {
        let is_first = (now.is_observer && !self.is_observer)
            || (now.has.harness && !self.has.harness)
            || (now.has.model && !self.has.model)
            || (now.has.pane && !self.has.pane)
            || (now.has.computer && !self.has.computer);
        if is_first {
            *self = Self {
                has: Has {
                    harness: self.has.harness || now.has.harness,
                    model: self.has.model || now.has.model,
                    pane: self.has.pane || now.has.pane,
                    computer: self.has.computer || now.has.computer,
                },
                ..now
            };
        }
        is_first
    }
}

/// Where the cards are. It changes only when a peer comes or goes, when its harness, model or pane
/// is first known, and with the width of the window, so that the graph holds still.
#[derive(Debug, Clone)]
pub(crate) struct Placement {
    width: i32,
    /// The free columns at each side for lines that go past cards.
    lanes: i32,
    /// The cards line by line. The first line is the observer's.
    lines: Vec<Vec<Slot>>,
    /// The ways of a full mesh of the peers. The links that there are take theirs from here, so
    /// that a link that comes back has its old way.
    mesh: Mesh,
}

#[derive(Debug, Clone, Default)]
struct Mesh {
    /// The key of each peer index that `routed` holds.
    keys: Vec<String>,
    routed: Routed,
    /// The row of each net that goes sideways, and the rows of each channel. Both are for the
    /// full mesh, with the links that are there or not, so that a link that comes moves no card
    /// and no line.
    tracks: Vec<BTreeMap<usize, i32>>,
    rows: Vec<i32>,
}

impl Mesh {
    fn new(topology: &Topology, cards: &[Vec<Card>], width: i32) -> Self {
        let keys = topology.peers.iter().map(|peer| peer.key.clone()).collect();
        let routed = best_route(&full_mesh(topology), cards, width);
        let (tracks, rows) = channels(&routed.ways, routed.lines.len());
        Self {
            keys,
            routed,
            tracks,
            rows,
        }
    }
}

/// The tracks of each of `count` channels for `ways`, and the rows that it needs.
fn channels(ways: &[Way], count: usize) -> (Vec<BTreeMap<usize, i32>>, Vec<i32>) {
    let used = tracks_used(ways, count).into_iter().enumerate();
    let channels = used.map(|(channel, (rows_of_nets, tracks))| {
        let is_crossed = ways
            .iter()
            .any(|way| way.first <= channel && channel <= way.last());
        // A row under the card, the sideways lines, and a row over the next card.
        let lines = tracks + 1 + i32::from(channel + 1 < count);
        // The box goes under the sideways lines, on a part that goes down.
        let room = if is_crossed { tracks + BOX_GAP } else { 0 };
        (rows_of_nets, lines.max(room))
    });
    channels.unzip()
}

/// The cards line by line, and the way of each link over them.
#[derive(Debug, Clone, Default)]
struct Routed {
    lines: Vec<Vec<Card>>,
    ways: Vec<Way>,
    undrawn: usize,
}

impl Placement {
    fn fresh(topology: &Topology, width: i32) -> Self {
        let layers = layers(topology);
        let slot = |peer: &usize| Slot::new(topology, *peer);
        let widest = (0..topology.peers.len())
            .map(|peer| card_width(topology, peer))
            .max()
            .unwrap_or(0);
        let mut best: Option<Self> = None;
        // More side lanes leave room for fewer columns, so take the fewest that draw every link of
        // a full mesh.
        let mut lanes = 0;
        while lanes == 0 || width - 2 * LANE * lanes >= widest {
            let mut placement = Self {
                width,
                lanes,
                lines: Vec::new(),
                mesh: Mesh::default(),
            };
            for layer in &layers {
                placement.lines.push(layer.iter().map(slot).collect());
            }
            placement.wrap();
            placement.mesh = Mesh::new(topology, &placement.cards(topology), width);
            let undrawn = placement.mesh.routed.undrawn;
            if best
                .as_ref()
                .is_none_or(|old| undrawn < old.mesh.routed.undrawn)
            {
                best = Some(placement);
            }
            if undrawn == 0 {
                break;
            }
            lanes += 1;
        }
        best.expect("the loop runs with no lane at least")
    }

    /// The cards and the way of each link that there is.
    fn drawn(&self, topology: &Topology) -> Layout {
        let (mut cards, ways, undrawn) = self.present(topology);
        let layout = lay_out(&mut cards, &ways, (&self.mesh.tracks, &self.mesh.rows));
        Layout {
            undrawn,
            width: self.width,
            ..layout
        }
    }

    /// The ways of the mesh for the links of `topology`, with its peer indices, and the number of
    /// links with no way.
    fn present(&self, topology: &Topology) -> (Vec<Vec<Card>>, Vec<Way>, usize) {
        let peers = topology.peers.iter().enumerate();
        let by_key = peers.map(|(index, peer)| (peer.key.as_str(), index));
        let now: HashMap<&str, usize> = by_key.collect();
        let peer_of = |old: usize| now[self.mesh.keys[old].as_str()];
        let pair = |one: usize, two: usize| (one.min(two), one.max(two));
        let links = topology.links.iter().enumerate();
        let by_ends = links.map(|(index, link)| (pair(link.ends.0, link.ends.1), index));
        let link_of: HashMap<(usize, usize), usize> = by_ends.collect();
        let ways = self.mesh.routed.ways.iter().filter_map(|way| {
            let ends = (peer_of(way.ends.0), peer_of(way.ends.1));
            let link = *link_of.get(&pair(ends.0, ends.1))?;
            Some(Way {
                ends,
                link,
                ..way.clone()
            })
        });
        let ways: Vec<Way> = ways.collect();
        let renumbered = |card: &Card| Card {
            peer: peer_of(card.peer),
            ..card.clone()
        };
        let routed = self.mesh.routed.lines.iter();
        let cards = routed.map(|line| line.iter().map(renumbered).collect());
        let undrawn = topology.links.len() - ways.len();
        (cards.collect(), ways, undrawn)
    }

    /// Whether it can be brought up to `topology`, or the cards have to be placed anew.
    fn is_of(&self, topology: &Topology, width: i32) -> bool {
        let mut slots = self.lines.iter().skip(1).flatten();
        let stays = |slot: &Slot| topology.peers.iter().any(|peer| peer.key == slot.key);
        // A window of another size, or another gossip.
        self.width == width && (self.lines.len() < 2 || slots.any(stays))
    }

    /// Takes out who left, adds who came, and reads what a card waited for. The others keep
    /// their line and their order.
    fn follow(mut self, topology: &Topology) -> Self {
        let peers = topology.peers.iter().enumerate();
        let by_key = peers.map(|(index, peer)| (peer.key.as_str(), index));
        let peer_of: HashMap<&str, usize> = by_key.collect();
        let mut here = HashSet::new();
        let mut is_changed = false;
        for line in &mut self.lines {
            let before = line.len();
            line.retain(|slot| peer_of.contains_key(slot.key.as_str()));
            is_changed |= line.len() != before;
            for slot in line {
                here.insert(slot.key.clone());
                let peer = peer_of[slot.key.as_str()];
                is_changed |= slot.read_first(Slot::new(topology, peer));
            }
        }
        let mut came: Vec<usize> = (0..topology.peers.len()).collect();
        came.retain(|peer| !here.contains(&topology.peers[*peer].key));
        let slots = came.into_iter().map(|peer| Slot::new(topology, peer));
        let mut new: Vec<Slot> = slots.collect();
        new.sort_by(|left, right| left.key.cmp(&right.key));
        is_changed |= !new.is_empty();
        if !is_changed {
            return self;
        }
        self.lines.retain(|line| !line.is_empty());
        for slot in new {
            match self.lines.len() {
                // The observer stays alone on its line.
                0 | 1 => self.lines.push(vec![slot]),
                count => self.lines[count - 1].push(slot),
            }
        }
        self.wrap();
        self.mesh = Mesh::new(topology, &self.cards(topology), self.width);
        self
    }

    /// Moves the last cards of a line that is too wide to the start of the next one.
    fn wrap(&mut self) {
        let usable = self.width - 2 * LANE * self.lanes;
        let mut line = 0;
        while line < self.lines.len() {
            let mut moved = Vec::new();
            while self.lines[line].len() > 1 && used(&self.lines[line], self.width) > usable {
                moved.extend(self.lines[line].pop());
            }
            line += 1;
            moved.reverse();
            match self.lines.get_mut(line) {
                Some(next) => drop(next.splice(0..0, moved)),
                None if moved.is_empty() => {}
                None => self.lines.push(moved),
            }
        }
    }

    /// The cards, line by line. Their `top` is still 0: the router gives it.
    fn cards(&self, topology: &Topology) -> Vec<Vec<Card>> {
        let peer_of = |key: &str| {
            let mut peers = topology.peers.iter();
            peers.position(|peer| peer.key == key)
        };
        let lines = self.lines.iter().map(|line| {
            let mut left = (self.width - used(line, self.width)) / 2;
            let cards = line.iter().filter_map(|slot| {
                let peer = peer_of(&slot.key)?;
                // Only a window that is narrower than one card cuts it.
                let width = slot.width.min(self.width).max(1);
                let card = Card {
                    peer,
                    left,
                    top: 0,
                    width,
                    height: card_height(peer, slot),
                };
                left += width + GAP;
                Some(card)
            });
            cards.collect()
        });
        lines.collect()
    }
}

/// The columns that the cards of a line take.
fn used(line: &[Slot], width: i32) -> i32 {
    let widths = line.iter().map(|slot| slot.width.min(width).max(1));
    let cards: i32 = widths.sum();
    let gaps = i32::try_from(line.len().saturating_sub(1)).unwrap_or(0);
    cards + gaps * GAP
}

/// The peers by their distance from the observer, in links. The peers that no link leads to are last.
fn layers(topology: &Topology) -> Vec<Vec<usize>> {
    let count = topology.peers.len();
    let mut next_to = vec![Vec::new(); count];
    for link in &topology.links {
        next_to[link.ends.0].push(link.ends.1);
        next_to[link.ends.1].push(link.ends.0);
    }
    let mut seen = vec![false; count];
    let mut layers: Vec<Vec<usize>> = Vec::new();
    let mut alone = Vec::new();
    for start in 0..count {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        if start > 0 && next_to[start].is_empty() {
            alone.push(start);
            continue;
        }
        walk(&next_to, start, (&mut seen, &mut layers));
    }
    if !alone.is_empty() {
        layers.push(alone);
    }
    layers
}

/// Adds the peers that `start` leads to, below the layers that are there.
fn walk(next_to: &[Vec<usize>], start: usize, (seen, layers): (&mut [bool], &mut Vec<Vec<usize>>)) {
    let mut queue = VecDeque::from([(start, layers.len())]);
    while let Some((peer, depth)) = queue.pop_front() {
        if layers.len() <= depth {
            layers.push(Vec::new());
        }
        layers[depth].push(peer);
        let new = next_to[peer].iter().copied();
        let new = new.filter(|other| !std::mem::replace(&mut seen[*other], true));
        queue.extend(new.map(|other| (other, depth + 1)));
    }
}

/// A card is as wide as its longest text needs.
fn card_width(topology: &Topology, peer: usize) -> i32 {
    let name = topology.name(peer);
    let peer = &topology.peers[peer];
    let told = [peer.harness.as_ref(), peer.model.as_ref()];
    let cells = told.into_iter().flatten();
    let cells = cells.map(|text| width::string_width(text));
    // The icon of the pane is in the row of the nickname, a space after it.
    let icon = if peer.open_pane().is_some() { 2 } else { 0 };
    let mut named = width::string_width(&name) + icon;
    // The longest ping or `quiet` text, a space and the icon of the computer.
    if shown_computer(peer).is_some() {
        named = named.max(STATUS_WIDTH + 2);
    }
    let cells = i32::try_from(cells.fold(named, usize::max)).unwrap_or(i32::MAX);
    cells.clamp(CARD_TEXT.0, CARD_TEXT.1) + ICON + CARD_SIDES
}

/// The height with the row for the progress of the open tasks, the room that a card is given.
fn card_height(peer: usize, slot: &Slot) -> i32 {
    if peer == 0 {
        OBSERVER_HEIGHT
    } else if slot.is_observer {
        // It has no tasks, and so no row for their progress. Its ping has one.
        OBSERVER_HEIGHT + 1
    } else {
        BARE_HEIGHT + i32::from(slot.has.harness) + i32::from(slot.has.model)
    }
}

/// The numbers from `first` to `last`, the other way round when `is_reversed`.
fn ordered((first, last): (i32, i32), is_reversed: bool) -> Vec<i32> {
    let mut numbers: Vec<i32> = (first..=last).collect();
    if is_reversed {
        numbers.reverse();
    }
    numbers
}

/// The boxes on the cell `(column, row)` of a segment that goes down, one for each left side.
fn slid(lefts: &[i32], (column, row): Point) -> impl Iterator<Item = Label> {
    lefts.iter().map(move |&left| Label {
        column,
        row,
        left,
        is_flat: false,
    })
}

/// The computer that the card of `peer` shows. An observer runs no agent, so it shows none.
pub(crate) fn shown_computer(peer: &Peer) -> Option<Computer> {
    peer.computer.filter(|_| !peer.is_observer)
}

/// The columns of the box of `link`, as wide as the longer of its texts.
fn box_length(link: &Link) -> usize {
    let place = link.place.map_or(0, |place| place.label().len());
    link.path.label().len().max(place) + BOX_SIDES
}

/// The columns that the box of `link` takes at `label`.
pub(crate) fn label_columns(link: &Link, label: &Label) -> Range<i32> {
    label.left..label.left + i32::try_from(box_length(link)).unwrap_or(0)
}

/// The rows that the box of `link` takes at `label`: the line goes through the second one.
pub(crate) fn label_rows(link: &Link, label: &Label) -> RangeInclusive<i32> {
    label.row - 1..=label.row + 1 + i32::from(link.place.is_some())
}

/// The rows between two lines of cards. All that goes through them is in here.
#[derive(Debug, Clone, Default)]
struct Channel {
    /// The columns with a vertical line, and the net of each one.
    columns: BTreeMap<i32, usize>,
}

impl Channel {
    /// Whether a line of another net is in `column`.
    fn is_taken(&self, column: i32, net: usize) -> bool {
        self.columns.get(&column).is_some_and(|other| *other != net)
    }

    /// Two lines next to each other are hard to tell apart, so both neighbors count.
    fn is_free(&self, column: i32, net: usize) -> bool {
        let mut near = self.columns.range(column - 1..=column + 1);
        near.all(|(_, other)| *other == net)
    }

    fn take(&mut self, column: i32, net: usize) {
        self.columns.insert(column, net);
    }
}

/// The way of one link: the column in which it goes down in each channel, from the one below its
/// upper card, and the column of its end.
/// The place of the upper card of a net.
type Net = (usize, usize);

/// The columns of a line, the column of its end, and if it goes up again.
type Columns = (Vec<i32>, i32, bool);

#[derive(Debug, Clone)]
struct Way {
    first: usize,
    columns: Vec<i32>,
    end: i32,
    /// Both cards are on one line, so the end goes up again.
    back_up: bool,
    ends: (usize, usize),
    link: usize,
    net: usize,
}

impl Way {
    /// The last channel that it goes through.
    fn last(&self) -> usize {
        self.first + self.columns.len() - 1
    }

    /// From the row `from` to the row `to`, over the rows that its net has in each channel.
    fn points(
        &self,
        (from, to): (i32, i32),
        (tracks, starts): (&[BTreeMap<usize, i32>], &[i32]),
    ) -> Vec<Point> {
        let mut column = self.columns[0];
        let mut points = vec![(column, from)];
        let nexts = self.columns[1..].iter().chain([&self.end]);
        for (next, channel) in nexts.zip(self.first..) {
            // A net can have a track for a link that is not there.
            let track = tracks[channel].get(&self.net);
            let line = track
                .filter(|_| column != *next)
                .map(|track| starts[channel] + 1 + track);
            points.extend(
                line.into_iter()
                    .flat_map(|line| [(column, line), (*next, line)]),
            );
            column = *next;
        }
        points.push((column, to));
        points.dedup();
        points
    }
}

struct Router {
    lines: Vec<Vec<Card>>,
    channels: Vec<Channel>,
    width: i32,
    /// The line and the place in it, by peer.
    places: BTreeMap<usize, (usize, usize)>,
    /// The upper cards of the lines that end at one side of a card, from the left to the right. The
    /// key is the peer, and if the lines come up from below.
    arrivals: BTreeMap<(usize, bool), Vec<usize>>,
}

impl Router {
    fn new(lines: Vec<Vec<Card>>, width: i32) -> Self {
        let mut places = BTreeMap::new();
        for (line, cards) in lines.iter().enumerate() {
            for (index, card) in cards.iter().enumerate() {
                places.insert(card.peer, (line, index));
            }
        }
        Self {
            channels: vec![Channel::default(); lines.len()],
            lines,
            width,
            places,
            arrivals: BTreeMap::new(),
        }
    }

    /// The links of one upper card are a net: they share their lines.
    /// The nets with a link of `first` are the first to take their columns.
    fn route(mut self, topology: &Topology, (order, first): (&[usize], &[usize])) -> Routed {
        let mut nets: BTreeMap<Net, Vec<(usize, usize)>> = BTreeMap::new();
        for &index in order {
            let link = &topology.links[index];
            let (one, two) = link.ends;
            let (upper, lower) = if self.places[&one] < self.places[&two] {
                (one, two)
            } else {
                (two, one)
            };
            let net = nets.entry(self.places[&upper]).or_default();
            net.push((lower, index));
            let back_up = self.places[&one].0 == self.places[&two].0;
            let arrivals = self.arrivals.entry((lower, back_up)).or_default();
            arrivals.push(upper);
        }
        for arrivals in self.arrivals.values_mut() {
            arrivals.sort_by_key(|upper| {
                let (line, index) = self.places[upper];
                self.lines[line][index].left
            });
        }
        let mut ways = Vec::new();
        let mut undrawn = 0;
        let mut nets: Vec<_> = nets.into_iter().collect();
        nets.sort_by_key(|(_, targets)| {
            let mut places = first.iter();
            let place = places.position(|link| targets.iter().any(|(_, other)| other == link));
            place.unwrap_or(first.len())
        });
        for (net, (place, mut targets)) in nets.into_iter().enumerate() {
            targets.sort_by_key(|(target, _)| self.places[target]);
            let mut trunk = Vec::new();
            for (target, link) in targets {
                match self.way(place, target, (net, &mut trunk)) {
                    Some((columns, end, back_up)) => ways.push(Way {
                        first: place.0,
                        columns,
                        end,
                        back_up,
                        ends: (self.lines[place.0][place.1].peer, target),
                        link,
                        net,
                    }),
                    None => undrawn += 1,
                }
            }
        }
        Routed {
            lines: self.lines,
            ways,
            undrawn,
        }
    }

    /// Takes the columns from the card at `place` to `target`. `trunk` holds the columns that
    /// the net has already, one for each channel.
    fn way(
        &mut self,
        place: (usize, usize),
        target: usize,
        (net, trunk): (usize, &mut Vec<i32>),
    ) -> Option<Columns> {
        let (first, index) = place;
        let to = self.places[&target];
        let back_up = to.0 == first;
        let last = if back_up { first } else { to.0 - 1 };
        let goal = self.lines[to.0][to.1].center();
        if trunk.is_empty() {
            let card = &self.lines[first][index];
            let column = self.port(card, (card.center(), first), net)?;
            self.channels[first].take(column, net);
            trunk.push(column);
        }
        while first + trunk.len() <= last {
            let channel = first + trunk.len() - 1;
            let from = trunk[trunk.len() - 1];
            let lanes = self.lanes(channel + 1);
            let both = [&self.channels[channel], &self.channels[channel + 1]];
            // With no column of its own, a line shares one: that is better than no line.
            let column: i32 = lanes.into_iter().min_by_key(|lane| {
                let is_taken = both.iter().any(|each| each.is_taken(*lane, net));
                let is_by_another = !both.iter().all(|each| each.is_free(*lane, net));
                let way = (lane - from).abs() + (lane - goal).abs();
                (is_taken, is_by_another, way)
            })?;
            self.channels[channel].take(column, net);
            self.channels[channel + 1].take(column, net);
            trunk.push(column);
        }
        let columns = trunk[..=last - first].to_vec();
        let above = columns[last - first];
        let card = &self.lines[to.0][to.1];
        let inside = (card.left + 2..card.left + card.width - 2).contains(&above);
        let source = self.lines[first][index].peer;
        let arrivals = &self.arrivals[&(target, back_up)];
        let near = if let [_] = arrivals.as_slice() {
            // Straight down when the card is right below.
            if inside && !back_up { above } else { goal }
        } else {
            // Side by side, so that there is room for each name.
            let at = arrivals.iter().position(|upper| *upper == source);
            let at = i32::try_from(at.unwrap_or(0)).unwrap_or(0) + 1;
            let count = i32::try_from(arrivals.len()).unwrap_or(1);
            card.left + card.width * at / (count + 1)
        };
        let end = self.port(card, (near, last), net)?;
        self.channels[last].take(end, net);
        Some((columns, end, back_up))
    }

    /// The column of a card that is nearest to `near`. A line takes a column of its own if there
    /// is one, and else shares one.
    fn port(&self, card: &Card, (near, channel): (i32, usize), net: usize) -> Option<i32> {
        let channel = &self.channels[channel];
        let open = card.left + 1..card.left + card.width - 1;
        open.min_by_key(|column| {
            let is_taken = channel.is_taken(*column, net);
            let is_by_another = !channel.is_free(*column, net);
            (is_taken, is_by_another, (column - near).abs())
        })
    }

    /// The columns in which a line can go past the cards of a line.
    fn lanes(&self, line: usize) -> Vec<i32> {
        let cards = &self.lines[line];
        let (Some(first), Some(last)) = (cards.first(), cards.last()) else {
            return Vec::new();
        };
        let mut lanes = Vec::new();
        let mut column = first.left - LANE;
        while column >= 0 {
            lanes.push(column);
            column -= LANE;
        }
        for card in &cards[..cards.len() - 1] {
            let end = card.left + card.width;
            lanes.extend([end + 1, end + 3, end + 5]);
        }
        column = last.left + last.width - 1 + LANE;
        while column < self.width {
            lanes.push(column);
            column += LANE;
        }
        lanes
    }
}

/// The row of each net that goes sideways in each channel, and the number of such rows.
fn tracks_used(ways: &[Way], channels: usize) -> Vec<(BTreeMap<usize, i32>, i32)> {
    let mut spans: Vec<BTreeMap<usize, (i32, i32)>> = vec![BTreeMap::new(); channels];
    for way in ways {
        let nexts = way.columns[1..].iter().chain([&way.end]);
        for ((column, next), channel) in way.columns.iter().zip(nexts).zip(way.first..) {
            let (first, last) = (*column.min(next), *column.max(next));
            let span = spans[channel].entry(way.net).or_insert((first, last));
            *span = (span.0.min(first), span.1.max(last));
        }
    }
    spans.iter().map(tracks).collect()
}

/// Puts the nets that go sideways in as few rows as they fit in.
fn tracks(spans: &BTreeMap<usize, (i32, i32)>) -> (BTreeMap<usize, i32>, i32) {
    let mut spans: Vec<(usize, (i32, i32))> = spans
        .iter()
        .map(|(net, span)| (*net, *span))
        .filter(|(_, (first, last))| first < last)
        .collect();
    spans.sort_by_key(|(_, (first, last))| last - first);
    let mut rows: Vec<Vec<(i32, i32)>> = Vec::new();
    let mut tracks = BTreeMap::new();
    for (net, (first, last)) in spans {
        let fits = |row: &Vec<(i32, i32)>| {
            let mut taken = row.iter();
            taken.all(|(from, to)| last + 1 < *from || to + 1 < first)
        };
        let row = rows.iter().position(fits).unwrap_or_else(|| {
            rows.push(Vec::new());
            rows.len() - 1
        });
        rows[row].push((first, last));
        tracks.insert(net, i32::try_from(row).unwrap_or(0));
    }
    (tracks, i32::try_from(rows.len()).unwrap_or(0))
}

/// Gives a row to all cards and lines, and each box the end of its line.
fn lay_out(
    lines: &mut [Vec<Card>],
    ways: &[Way],
    (tracks, kept): (&[BTreeMap<usize, i32>], &[i32]),
) -> Layout {
    let mut starts = Vec::new();
    let mut row = 0;
    for (cards, height) in lines.iter_mut().zip(kept) {
        for card in cards.iter_mut() {
            card.top = row;
        }
        let heights = cards.iter().map(|card| card.height);
        row += heights.max().unwrap_or(0);
        starts.push(row);
        row += height;
    }
    starts.push(row + 1);
    // The cards of a line can have different heights, and each line touches its card.
    let below: BTreeMap<usize, i32> = lines
        .iter()
        .flatten()
        .map(|card| (card.peer, card.top + card.height))
        .collect();
    let routes = ways.iter().map(|way| {
        let end = if way.back_up {
            below[&way.ends.1]
        } else {
            lines[way.last() + 1][0].top - 1
        };
        Route {
            points: way.points((below[&way.ends.0], end), (tracks, &starts)),
            ends: way.ends,
            link: way.link,
        }
    });
    let routes = routes.collect();
    Layout {
        cards: lines.iter().flatten().cloned().collect(),
        routes,
        undrawn: 0,
        height: 0,
        reserved: row,
        width: 0,
    }
}
