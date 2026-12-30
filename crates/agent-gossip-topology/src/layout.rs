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
/// The columns that the name of a path can go past the side of its card.
const OVERHANG: i32 = 3;
/// The columns that a side lane of the window takes.
const LANE: i32 = 2;
/// How often to route the links, each time in another order.
const TRIES: usize = 4;
/// A channel keeps a row for the sideways lines of each card above it, up to this many: that is
/// room for a full mesh of this size and one peer more, so that a link that comes later moves no
/// card.
const RESERVED_TRACKS: usize = 8;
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
    /// The place in the middle of the name of the path. It covers the line, and no other line goes
    /// through [`label_columns`] there.
    pub label: Option<Point>,
}

/// Where the cards and the lines go. It is never wider than the window.
#[derive(Debug, Clone, Default)]
pub(crate) struct Layout {
    pub cards: Vec<Card>,
    pub routes: Vec<Route>,
    /// The links with no free lane.
    pub undrawn: usize,
    /// The lines with no room for the name of their path.
    pub unnamed: usize,
    pub height: i32,
    /// The rows for sideways lines that each channel needed.
    used_tracks: Vec<usize>,
}

impl Route {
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
    /// first, and the links routed over them.
    pub(crate) fn placed(
        placement: &mut Option<Placement>,
        topology: &Topology,
        width: i32,
    ) -> Self {
        let placement: &mut Placement = match placement.take() {
            Some(old) if old.is_of(topology, width) => placement.insert(old.follow(topology)),
            Some(_) | None => placement.insert(Placement::fresh(topology, width)),
        };
        let cards = placement.cards(topology);
        let mut layout = best_route(topology, &cards, width, Some(&placement.tracks));
        layout.cut_idle_cards(topology);
        layout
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

    /// The links, of `count`, with no line or no name.
    fn unnamed_links(&self, count: usize) -> Vec<usize> {
        let named = |link: usize| {
            let mut routes = self.routes.iter();
            routes.any(|route| route.link == link && route.label.is_some())
        };
        (0..count).filter(|link| !named(*link)).collect()
    }
}

/// Routes the links over `cards` until all of them are drawn with their names, or gives the
/// try that misses the fewest. `tracks` are the rows for sideways lines of each channel, and
/// with none a channel takes what it needs.
fn best_route(
    topology: &Topology,
    cards: &[Vec<Card>],
    width: i32,
    tracks: Option<&[usize]>,
) -> Layout {
    let missing = |layout: &Layout| (layout.undrawn, layout.unnamed);
    // The order of the screen must not depend on the order of a snapshot.
    let order = links_by_key(topology);
    let mut best: Option<Layout> = None;
    // The links that found no room go first in the next try.
    let mut first = Vec::new();
    for _ in 0..TRIES {
        let router = Router::new(cards.to_vec(), width, tracks);
        let layout = router.route(topology, (&order, &first));
        if missing(&layout) == (0, 0) {
            return layout;
        }
        let unnamed = layout.unnamed_links(topology.links.len());
        let mut failed = order.clone();
        failed.retain(|link| unnamed.contains(link));
        if best
            .as_ref()
            .is_none_or(|old| missing(&layout) < missing(old))
        {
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
    /// The rows for sideways lines below each line.
    tracks: Vec<usize>,
}

impl Placement {
    fn fresh(topology: &Topology, width: i32) -> Self {
        let layers = layers(topology);
        let slot = |peer: &usize| Slot::new(topology, *peer);
        let widest = (0..topology.peers.len())
            .map(|peer| card_width(topology, peer))
            .max()
            .unwrap_or(0);
        let mut best: Option<((usize, usize, usize), Self, Layout)> = None;
        // More side lanes leave room for fewer columns, so take the fewest that show every link
        // with its name, those of a full mesh that may come later included.
        let mesh = (topology.peers.len() <= RESERVED_TRACKS).then(|| full_mesh(topology));
        let mut lanes = 0;
        while lanes == 0 || width - 2 * LANE * lanes >= widest {
            let mut placement = Self {
                width,
                lanes,
                lines: Vec::new(),
                tracks: Vec::new(),
            };
            for layer in &layers {
                placement.lines.push(layer.iter().map(slot).collect());
            }
            placement.wrap();
            let cards = placement.cards(topology);
            let layout = best_route(topology, &cards, width, None);
            let later = mesh.as_ref();
            let later = later.map_or(0, |full| best_route(full, &cards, width, None).undrawn);
            let missing = (layout.undrawn, later, layout.unnamed);
            if best.as_ref().is_none_or(|old| missing < old.0) {
                best = Some((missing, placement, layout));
            }
            if missing == (0, 0, 0) {
                break;
            }
            lanes += 1;
        }
        let (_, mut placement, layout) = best.expect("the loop runs with no lane at least");
        let all = 0..placement.lines.len();
        let tracks = all.map(|line| placement.spare(line).max(layout.used_tracks[line]));
        placement.tracks = tracks.collect();
        placement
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
        let kept = std::mem::take(&mut self.lines).into_iter().zip(self.tracks);
        (self.lines, self.tracks) = kept.filter(|(line, _)| !line.is_empty()).unzip();
        for slot in new {
            match self.lines.len() {
                // The observer stays alone on its line.
                0 | 1 => self.lines.push(vec![slot]),
                count => self.lines[count - 1].push(slot),
            }
        }
        self.wrap();
        for line in 0..self.lines.len() {
            let spare = self.spare(line);
            match self.tracks.get_mut(line) {
                Some(tracks) => *tracks = (*tracks).max(spare),
                None => self.tracks.push(spare),
            }
        }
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

    /// The rows that the channel below `line` keeps for links to come.
    fn spare(&self, line: usize) -> usize {
        let above = self.lines[..=line].iter().map(Vec::len);
        above.sum::<usize>().min(RESERVED_TRACKS)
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
pub(crate) fn label_columns(path: Option<Path>, column: i32) -> Range<i32> {
    // A line with no name takes its own column.
    let length = path.map_or(1, |path| path.label().len() + BOX_SIDES);
    let length = i32::try_from(length).unwrap_or(1);
    let first = column - length / 2;
    first..first + length
}

/// The rows between two lines of cards. All that goes through them is in here.
#[derive(Debug, Clone, Default)]
struct Channel {
    /// The columns with a vertical line, and the net of each one.
    columns: BTreeMap<i32, usize>,
    /// The columns with the name of a path, which no line may go through.
    names: BTreeSet<i32>,
    /// The first and the last column of each net.
    spans: BTreeMap<usize, (i32, i32)>,
}

impl Channel {
    fn is_named(&self, column: i32) -> bool {
        self.names.contains(&column)
    }

    /// Whether a line in `column` would touch the name of a path.
    fn is_by_a_name(&self, column: i32) -> bool {
        let mut near = self.names.range(column - 1..=column + 1);
        near.next().is_some()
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
/// Takes the name off each line where another line touches its box: with no room, a
/// line goes beside a name before it goes nowhere.
fn drop_touched_names(routes: &mut [Route], ways: &[&Way]) {
    let touched: Vec<usize> = routes
        .iter()
        .zip(ways)
        .enumerate()
        .filter_map(|(at, (route, way))| {
            let (column, row) = route.label?;
            let name = label_columns(way.named, column);
            let near = name.start - 1..name.end + 1;
            let is_touched = (row - BOX_ROWS / 2..=row + BOX_ROWS / 2).any(|row| {
                let mut others = routes.iter().enumerate();
                others.any(|(other, line)| other != at && line.covers(&near, row))
            });
            is_touched.then_some(at)
        })
        .collect();
    for at in touched {
        routes[at].label = None;
    }
}

/// The place of the upper card of a net.
type Net = (usize, usize);

/// The columns of a line, the column of its end, if it goes up again, and the path whose
/// name it has.
type Columns = (Vec<i32>, i32, bool, Option<Path>);

struct Way {
    first: usize,
    columns: Vec<i32>,
    end: i32,
    /// Both cards are on one line, so the end goes up again.
    back_up: bool,
    ends: (usize, usize),
    /// The path whose name is on the line, if there is room for it.
    named: Option<Path>,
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
    /// The rows for sideways lines of each channel, when they are fixed.
    tracks: Option<Vec<usize>>,
}

impl Router {
    fn new(lines: Vec<Vec<Card>>, width: i32, tracks: Option<&[usize]>) -> Self {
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
            tracks: tracks.map(<[usize]>::to_vec),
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
                let path = topology.links[link].path;
                match self.way(place, (target, path), (net, &mut trunk)) {
                    Some((columns, end, back_up, named)) => ways.push(Way {
                        first: place.0,
                        columns,
                        end,
                        back_up,
                        ends: (self.lines[place.0][place.1].peer, target),
                        named,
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
        (target, path): (usize, Path),
        (net, trunk): (usize, &mut Vec<i32>),
    ) -> Option<Columns> {
        let (first, index) = place;
        let to = self.places[&target];
        let back_up = to.0 == first;
        let last = if back_up { first } else { to.0 - 1 };
        let goal = self.lines[to.0][to.1].center();
        if trunk.is_empty() {
            let card = &self.lines[first][index];
            let column = self.port(card, (card.center(), first), (net, None))?;
            self.channels[first].take(column, net);
            trunk.push(column);
        }
        while first + trunk.len() <= last {
            let channel = first + trunk.len() - 1;
            let from = trunk[trunk.len() - 1];
            let lanes = self.lanes(channel + 1);
            let both = [&self.channels[channel], &self.channels[channel + 1]];
            let is_clear = |lane: &i32| both.iter().all(|each| !each.is_named(*lane));
            let open = lanes.into_iter().filter(is_clear);
            // With no column of its own, a line shares one: that is better than no line.
            let column: i32 = open.min_by_key(|lane| {
                let is_shared = !both.iter().all(|each| each.is_free(*lane, net));
                let is_by_a_name = both.iter().any(|each| each.is_by_a_name(*lane));
                (
                    is_by_a_name,
                    is_shared,
                    (lane - from).abs() + (lane - goal).abs(),
                )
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
        let with_name = self.port(card, (near, last), (net, Some(path)));
        let (end, named) = match with_name {
            Some(end) => (end, Some(path)),
            // A line with no name is better than no line.
            None => (self.port(card, (near, last), (net, None))?, None),
        };
        self.channels[last].take(end, net);
        for column in label_columns(named, end) {
            self.channels[last].columns.insert(column, net);
            if named.is_some() {
                self.channels[last].names.insert(column);
            }
        }
        Some((columns, end, back_up, named))
    }

    /// The column of a card that is nearest to `near`, with room for the name of the path. A line
    /// with no name takes a column of its own if there is one, and else shares one.
    fn port(
        &self,
        card: &Card,
        (near, channel): (i32, usize),
        (net, path): (usize, Option<Path>),
    ) -> Option<i32> {
        let channel = &self.channels[channel];
        let is_open = |column: &i32| {
            let mut columns = label_columns(path, *column);
            columns.start >= (card.left - OVERHANG).max(0)
                && columns.end <= (card.left + card.width + OVERHANG).min(self.width)
                && columns.all(|cell| match path {
                    Some(_) => channel.is_free(cell, net),
                    None => !channel.is_named(cell),
                })
        };
        let open = (card.left + 1..card.left + card.width - 1).filter(is_open);
        open.min_by_key(|column| {
            let is_shared = !channel.is_free(*column, net);
            (
                channel.is_by_a_name(*column),
                is_shared,
                (column - near).abs(),
            )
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

    /// Gives each channel its rows, and with that a row to all cards and lines. A line with no
    /// room among the fixed rows of a channel is not drawn.
    fn finish(mut self, ways: &[Way], mut undrawn: usize) -> Layout {
        let mut tracks = Vec::new();
        let mut starts = Vec::new();
        let mut used_tracks = Vec::new();
        let mut row = 0;
        let count = self.lines.len();
        for (index, (cards, channel)) in self.lines.iter_mut().zip(&self.channels).enumerate() {
            for card in cards.iter_mut() {
                card.top = row;
            }
            let heights = cards.iter().map(|card| card.height);
            row += heights.max().unwrap_or(0);
            starts.push(row);
            let (mut rows, used) = channel.tracks();
            used_tracks.push(usize::try_from(used).unwrap_or(0));
            let fixed = self.tracks.as_deref();
            let kept = fixed.map_or(used_tracks[index], |told| told[index]);
            let spare = i32::try_from(kept).unwrap_or(0);
            rows.retain(|_, track| *track < spare);
            // The names at the cards above are over the sideways lines and those at the cards
            // below are under them, each with a row of its line between it and its card.
            for track in rows.values_mut() {
                *track += BOX_ROWS;
            }
            tracks.push(rows);
            let names_above = 1 + BOX_ROWS + spare;
            row += if index + 1 == count {
                names_above
            } else {
                names_above + BOX_ROWS + 1
            };
        }
        starts.push(row + 1);
        let has_room = |way: &Way| {
            let mut channels = way.first..=way.last();
            channels.all(|channel| {
                let is_sideways = self.channels[channel]
                    .spans
                    .get(&way.net)
                    .is_some_and(|(first, last)| first < last);
                !is_sideways || tracks[channel].contains_key(&way.net)
            })
        };
        let (ways, lost): (Vec<&Way>, Vec<&Way>) = ways.iter().partition(|way| has_room(way));
        undrawn += lost.len();
        // The cards of a line can have different heights, and each line touches its card.
        let below = |peer: usize| {
            let (line, index) = self.places[&peer];
            let card = &self.lines[line][index];
            card.top + card.height
        };
        let routes = ways.iter().map(|way| {
            let end = if way.back_up {
                below(way.ends.1)
            } else {
                self.lines[way.last() + 1][0].top - 1
            };
            let to_name = 1 + BOX_ROWS / 2;
            let label_row = if way.back_up {
                end + to_name
            } else {
                end - to_name
            };
            Route {
                points: way.points((below(way.ends.0), end), (&tracks, &starts)),
                ends: way.ends,
                link: way.link,
                label: way.named.map(|_| (way.end, label_row)),
            }
        });
        let mut routes: Vec<Route> = routes.collect();
        drop_touched_names(&mut routes, &ways);
        let unnamed = routes.iter().filter(|route| route.label.is_none()).count();
        let cards = self.lines.into_iter().flatten().collect();
        Layout {
            unnamed,
            routes,
            cards,
            undrawn,
            height: row,
            used_tracks,
        }
    }
}
