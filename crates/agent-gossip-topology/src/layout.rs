use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Range;

use visage_tui::tui::width;

use crate::topology::{Link, Path, Topology};
use crate::widgets::{BOX_ROWS, BOX_SIDES};

/// The border and one empty column, at both sides of a card.
const CARD_SIDES: i32 = 4;
/// The icon before each text, and a space.
const ICON: i32 = 2;
/// The columns of the text in a card. The low end is for the status and the progress, which
/// change all the time and must not move the cards. A longer text than the high end is cut.
const CARD_TEXT: (i32, i32) = (10, 26);
/// Two borders, and the nickname, the harness, the model and the status.
const CARD_HEIGHT: i32 = 6;
/// Two borders, the nickname and `observer`. The observer is alone on its line.
const OBSERVER_HEIGHT: i32 = 4;
/// The columns between two cards. Three lines with a free column at each side go through it.
const GAP: i32 = 7;
/// The columns that a side lane of the window takes.
const LANE: i32 = 2;
/// How often to route the links, each time in another order.
const TRIES: usize = 4;
/// The rows that a name box and the gap over it take in the reserved rows.
const NAME_ROWS: i32 = BOX_ROWS + 1;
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
}

#[derive(Debug, Clone)]
pub(crate) struct Route {
    /// From the end that is higher on the screen to the other one.
    pub points: Vec<Point>,
    pub ends: (usize, usize),
    /// The index in [`Topology::links`].
    pub link: usize,
    /// The box with the name of the path.
    pub label: Label,
}

/// Where the box of a name is: its middle, on a segment of its line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Label {
    pub column: i32,
    pub row: i32,
    /// On a segment that goes sideways, so the line joins the box at its sides.
    pub is_flat: bool,
}

/// Where the cards and the lines go. It is never wider than the window.
#[derive(Debug, Clone, Default)]
pub(crate) struct Layout {
    pub cards: Vec<Card>,
    pub routes: Vec<Route>,
    /// The links with no free lane.
    pub undrawn: usize,
    pub height: i32,
}

impl Route {
    /// The places for the name on each segment, the ones near its last end first.
    fn places(&self) -> Vec<Label> {
        let mut places = Vec::new();
        for pair in self.points.windows(2).rev() {
            let [from, to] = [pair[0], pair[1]];
            let is_flat = from.1 == to.1;
            // The corners and the ends stay out of the box.
            let (first, last, margin) = if is_flat {
                let margin = label_columns(Path::IpRelay, 0).end + 1;
                (from.0.min(to.0), from.0.max(to.0), margin)
            } else {
                (from.1.min(to.1), from.1.max(to.1), BOX_ROWS / 2 + 1)
            };
            let along = (first + margin..=last - margin).map(|at| Label {
                column: if is_flat { at } else { from.0 },
                row: if is_flat { from.1 } else { at },
                is_flat,
            });
            let start = places.len();
            places.extend(along);
            if to.0 + to.1 >= from.0 + from.1 {
                places[start..].reverse();
            }
        }
        places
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
        // Each box keeps its place in the mesh, unless that hides whose box it is.
        let all = (0..layout.routes.len()).collect();
        layout.place_names(&all, width);
        layout.cut_idle_cards(topology);
        layout
    }

    /// Puts the box of each route on its line, and gives the routes that found no place that
    /// tells whose box it is. A route in `own` has rows for its box, and keeps it there unless that hides whose box it is.
    ///
    /// A place that touches nothing is the first choice, then one where other lines only pass
    /// behind the box.
    fn place_names(&mut self, own: &BTreeSet<usize>, width: i32) -> Vec<usize> {
        let mut boxes: Vec<Label> = Vec::new();
        let mut open = Vec::new();
        for at in 0..self.routes.len() {
            let home = self.routes[at].label;
            if own.contains(&at) && self.is_apart((at, home), &boxes, width) {
                boxes.push(home);
            } else {
                open.push(at);
            }
        }
        let mut lost = Vec::new();
        for at in open {
            let places = self.routes[at].places();
            let is_apart = |label: &&Label| self.is_apart((at, **label), &boxes, width);
            let free = places
                .iter()
                .filter(is_apart)
                .find(|label| !self.is_crossed(at, **label));
            match free.or_else(|| places.iter().find(is_apart)).copied() {
                Some(label) => {
                    self.routes[at].label = label;
                    boxes.push(label);
                }
                None => lost.push(at),
            }
        }
        lost
    }

    /// Whether the box of the route `at`, put at `label`, is clear of the boxes and the cards, and
    /// no other line has a corner or an end under it or runs along its line.
    fn is_apart(&self, (at, label): (usize, Label), boxes: &[Label], width: i32) -> bool {
        // The widest name, so that a change of path moves no box.
        let columns = label_columns(Path::IpRelay, label.column);
        let near = columns.start - 1..columns.end + 1;
        let rows = label.row - 1..=label.row + 1;
        let is_inside = columns.start >= 0 && columns.end <= width && *rows.start() >= 0;
        // A row of its line stays between a box and a card.
        let is_by_card = self.cards.iter().any(|card| {
            let is_level = card.top <= label.row + 2 && label.row - 2 < card.top + card.height;
            is_level && card.left < near.end && near.start < card.left + card.width
        });
        let is_by_box = boxes.iter().any(|other| {
            let theirs = label_columns(Path::IpRelay, other.column);
            let is_level = (other.row - label.row).abs() < BOX_ROWS;
            is_level && theirs.start < near.end && near.start < theirs.end
        });
        if !is_inside || is_by_card || is_by_box {
            return false;
        }
        let own = &self.routes[at];
        // Its own line only goes straight through.
        let is_own_clear = if label.is_flat {
            !own.covers(&near, label.row - 1) && !own.covers(&near, label.row + 1)
        } else {
            let left = near.start..label.column;
            let right = label.column + 1..near.end;
            let is_beside = |row| own.covers(&left, row) || own.covers(&right, row);
            !rows.clone().any(is_beside)
        };
        let joint = label.column..label.column + 1;
        let is_on = |route: &Route| {
            let mut points = route.points.iter();
            let has_corner =
                points.any(|(column, row)| columns.contains(column) && rows.contains(row));
            let is_along = if label.is_flat {
                route.covers(&columns, label.row)
            } else {
                rows.clone().any(|row| route.covers(&joint, row))
            };
            has_corner || is_along
        };
        let mut others = self.routes.iter().enumerate();
        is_own_clear && !others.any(|(other, route)| other != at && is_on(route))
    }

    /// Whether another line goes by the box of the route `at` at `label`.
    fn is_crossed(&self, at: usize, label: Label) -> bool {
        let columns = label_columns(Path::IpRelay, label.column);
        let near = columns.start - 1..columns.end + 1;
        let rows = label.row - 1..=label.row + 1;
        let crosses = |route: &Route| rows.clone().any(|row| route.covers(&near, row));
        let mut others = self.routes.iter().enumerate();
        others.any(|(other, route)| other != at && crosses(route))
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
fn best_route(topology: &Topology, cards: &[Vec<Card>], width: i32) -> Layout {
    // The order of the screen must not depend on the order of a snapshot.
    let order = links_by_key(topology);
    let mut best: Option<Layout> = None;
    // The links that found no room go first in the next try.
    let mut first = Vec::new();
    for _ in 0..TRIES {
        let router = Router::new(cards.to_vec(), width);
        let layout = router.route(topology, (&order, &first));
        if layout.undrawn == 0 {
            return layout;
        }
        let mut failed = order.clone();
        failed.retain(|link| layout.routes.iter().all(|route| route.link != *link));
        if best.as_ref().is_none_or(|old| layout.undrawn < old.undrawn) {
            best = Some(layout);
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
            path: Path::IpRelay,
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
    has_harness: bool,
    has_model: bool,
}

impl Slot {
    fn new(topology: &Topology, peer: usize) -> Self {
        let told = &topology.peers[peer];
        Self {
            key: told.key.clone(),
            width: card_width(topology, peer),
            has_harness: told.harness.is_some(),
            has_model: told.model.is_some(),
        }
    }

    /// Takes `now` when it knows a harness or a model that had not arrived, and tells whether it
    /// did.
    fn read_first(&mut self, now: Self) -> bool {
        let is_first = (now.has_harness && !self.has_harness) || (now.has_model && !self.has_model);
        if is_first {
            *self = now;
        }
        is_first
    }
}

/// Where the cards are. It changes only when a peer comes or goes, when its harness or model is
/// first known, and with the width of the window, so that the graph holds still.
#[derive(Debug, Clone)]
pub(crate) struct Placement {
    width: i32,
    /// The free columns at each side for lines that go past cards.
    lanes: i32,
    /// The cards line by line. The first line is the observer's.
    lines: Vec<Vec<Slot>>,
    /// The lines of a full mesh of the peers. The links that there are take theirs from here, so
    /// that a link that comes or goes moves nothing.
    mesh: Mesh,
}

/// The ends of a line, by the peer indices of now, and its way in the mesh.
type Line<'mesh> = ((usize, usize), &'mesh Route);

#[derive(Debug, Clone, Default)]
struct Mesh {
    /// The key of each peer index that `layout` holds.
    keys: Vec<String>,
    layout: Layout,
}

impl Mesh {
    fn new(topology: &Topology, cards: &[Vec<Card>], width: i32) -> Self {
        let keys = topology.peers.iter().map(|peer| peer.key.clone()).collect();
        let layout = best_route(&full_mesh(topology), cards, width);
        Self { keys, layout }
    }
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
            let undrawn = placement.mesh.layout.undrawn;
            if best
                .as_ref()
                .is_none_or(|old| undrawn < old.mesh.layout.undrawn)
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

    /// The cards, and the line of the mesh for each link that there is.
    fn drawn(&self, topology: &Topology) -> Layout {
        let peers = topology.peers.iter().enumerate();
        let by_key = peers.map(|(index, peer)| (peer.key.as_str(), index));
        let now: HashMap<&str, usize> = by_key.collect();
        let peer_of = |old: usize| now[self.mesh.keys[old].as_str()];
        let pair = |one: usize, two: usize| (one.min(two), one.max(two));
        let lines = self.mesh.layout.routes.iter().map(|route| {
            let ends = (peer_of(route.ends.0), peer_of(route.ends.1));
            (pair(ends.0, ends.1), (ends, route))
        });
        let lines: HashMap<(usize, usize), Line<'_>> = lines.collect();
        let mut routes = Vec::new();
        let mut undrawn = 0;
        for link in links_by_key(topology) {
            let (one, two) = topology.links[link].ends;
            match lines.get(&pair(one, two)) {
                Some((ends, route)) => routes.push(Route {
                    ends: *ends,
                    link,
                    ..(*route).clone()
                }),
                None => undrawn += 1,
            }
        }
        let cards = self.mesh.layout.cards.iter().map(|card| Card {
            peer: peer_of(card.peer),
            ..card.clone()
        });
        Layout {
            cards: cards.collect(),
            routes,
            undrawn,
            height: self.mesh.layout.height,
        }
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
                    height: card_height(peer),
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
    let texts = [Some(&name), peer.harness.as_ref(), peer.model.as_ref()];
    let cells = texts
        .into_iter()
        .flatten()
        .map(|text| width::string_width(text));
    let cells = i32::try_from(cells.max().unwrap_or(0)).unwrap_or(i32::MAX);
    cells.clamp(CARD_TEXT.0, CARD_TEXT.1) + ICON + CARD_SIDES
}

/// The height with the row for the progress of the open tasks, the room that a card is given.
fn card_height(peer: usize) -> i32 {
    if peer == 0 {
        OBSERVER_HEIGHT
    } else {
        CARD_HEIGHT + 1
    }
}

/// The columns of the name of `path` on a line that goes down in `column`.
pub(crate) fn label_columns(path: Path, column: i32) -> Range<i32> {
    let length = path.label().len() + BOX_SIDES;
    let length = i32::try_from(length).unwrap_or(1);
    let first = column - length / 2;
    first..first + length
}

/// The rows between two lines of cards. All that goes through them is in here.
#[derive(Debug, Clone, Default)]
struct Channel {
    /// The columns with a vertical line, and the net of each one.
    columns: BTreeMap<i32, usize>,
    /// The first and the last column of each net.
    spans: BTreeMap<usize, (i32, i32)>,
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
        let span = self.spans.entry(net).or_insert((column, column));
        *span = (span.0.min(column), span.1.max(column));
    }

    /// The row of each net that goes sideways, and the number of such rows.
    fn tracks(&self) -> (BTreeMap<usize, i32>, i32) {
        let mut spans: Vec<(usize, (i32, i32))> = self
            .spans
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
}

/// The way of one link: the column in which it goes down in each channel, from the one below its
/// upper card, and the column of its end.
/// The place of the upper card of a net.
type Net = (usize, usize);

/// The columns of a line, the column of its end, and if it goes up again.
type Columns = (Vec<i32>, i32, bool);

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
            let line = tracks[channel]
                .get(&self.net)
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
    fn route(mut self, topology: &Topology, (order, first): (&[usize], &[usize])) -> Layout {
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
        self.finish(&ways, undrawn)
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

    /// The column of a card that is nearest to `near`, with room for the box of a name. A line
    /// takes a column of its own if there is one, and else shares one.
    fn port(&self, card: &Card, (near, channel): (i32, usize), net: usize) -> Option<i32> {
        let channel = &self.channels[channel];
        let is_inside = |column: &i32| {
            let name = label_columns(Path::IpRelay, *column);
            name.start >= 0 && name.end <= self.width
        };
        let open = (card.left + 1..card.left + card.width - 1).filter(is_inside);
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

    /// Gives a row to all cards, lines and names. Only a box with no free place on its line gets
    /// rows of its own, and each such box can free places for others.
    fn finish(mut self, ways: &[Way], undrawn: usize) -> Layout {
        let mut own = BTreeSet::new();
        loop {
            let mut layout = self.lay_out(ways, &own);
            let mut lost = layout.place_names(&own, self.width);
            lost.retain(|at| !own.contains(at));
            if lost.is_empty() {
                return Layout { undrawn, ..layout };
            }
            own.extend(lost);
        }
    }

    /// The layout with rows of their own for the boxes of the ways in `own`.
    fn lay_out(&mut self, ways: &[Way], own: &BTreeSet<usize>) -> Layout {
        let mut tracks = Vec::new();
        let mut starts = Vec::new();
        let mut labels = vec![0; ways.len()];
        let mut row = 0;
        let count = self.lines.len();
        for (index, (cards, channel)) in self.lines.iter_mut().zip(&self.channels).enumerate() {
            for card in cards.iter_mut() {
                card.top = row;
            }
            let heights = cards.iter().map(|card| card.height);
            row += heights.max().unwrap_or(0);
            starts.push(row);
            // The boxes at the cards above are over the sideways lines and those at the cards
            // below are under them, each with a row of its line between it and its card.
            let above = name_slots(ways, |way| {
                own.contains(&way) && ways[way].back_up && ways[way].first == index
            });
            let below = name_slots(ways, |way| {
                own.contains(&way) && !ways[way].back_up && ways[way].last() == index
            });
            let names_above = 1 + NAME_ROWS * above.count;
            for (way, slot) in above.slots {
                labels[way] = row + 2 + NAME_ROWS * slot;
            }
            let (mut rows, used) = channel.tracks();
            for track in rows.values_mut() {
                *track += names_above - 1;
            }
            tracks.push(rows);
            row += names_above + used;
            if index + 1 < count {
                row += NAME_ROWS * below.count + 1;
            }
            for (way, slot) in below.slots {
                labels[way] = row - 3 - NAME_ROWS * slot;
            }
        }
        starts.push(row + 1);
        // The cards of a line can have different heights, and each line touches its card.
        let below = |peer: usize| {
            let (line, index) = self.places[&peer];
            let card = &self.lines[line][index];
            card.top + card.height
        };
        let routes = ways.iter().zip(labels).map(|(way, label_row)| {
            let end = if way.back_up {
                below(way.ends.1)
            } else {
                self.lines[way.last() + 1][0].top - 1
            };
            Route {
                points: way.points((below(way.ends.0), end), (&tracks, &starts)),
                ends: way.ends,
                link: way.link,
                label: Label {
                    column: way.end,
                    row: label_row,
                    is_flat: false,
                },
            }
        });
        let routes = routes.collect();
        Layout {
            cards: self.lines.iter().flatten().cloned().collect(),
            routes,
            undrawn: 0,
            height: row,
        }
    }
}

/// The rows of names at one side of a channel.
struct NameSlots {
    /// The slot of each way, the nearest to the card first.
    slots: Vec<(usize, i32)>,
    count: i32,
}

/// Puts the boxes of the ways that `is_here` picks in as few slots as they fit in side by side.
fn name_slots(ways: &[Way], is_here: impl Fn(usize) -> bool) -> NameSlots {
    let mut here: Vec<usize> = (0..ways.len()).filter(|way| is_here(*way)).collect();
    here.sort_by_key(|way| (ways[*way].end, ways[*way].net));
    // The column after the last box of each slot.
    let mut taken: Vec<i32> = Vec::new();
    let mut slots = Vec::new();
    for way in here {
        let name = label_columns(Path::IpRelay, ways[way].end);
        let free = taken.iter().position(|end| *end < name.start);
        let slot = free.unwrap_or(taken.len());
        match taken.get_mut(slot) {
            Some(end) => *end = name.end,
            None => taken.push(name.end),
        }
        slots.push((way, i32::try_from(slot).unwrap_or(0)));
    }
    let count = i32::try_from(taken.len()).unwrap_or(0);
    NameSlots { slots, count }
}
