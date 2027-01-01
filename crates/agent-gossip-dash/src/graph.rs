//! The peers and the lines between them.

use std::collections::BTreeSet;

use visage_tui::{
    AlignItems, Animation, Attrs, Border, Color, DivProps, FlexDirection, Position, View, Wire,
};

use crate::layout::{CARD_SIDES, Card, Label, Layout, Route, label_rows, shown_computer};
use crate::panels::{SIDES, dots};
use crate::topology::{Computer, Link, Peer, Place, Topology};
use crate::widgets::{Joint, SELECTED, flexible, name_box, row, styled, text};

/// The selected peer, its links, and the peers at their other ends.
struct Focus {
    selected: usize,
    links: BTreeSet<usize>,
    peers: BTreeSet<usize>,
}

impl Focus {
    fn new(topology: &Topology, selected: usize) -> Self {
        let links = topology.links.iter().enumerate().filter(|(_, link)| {
            let (one, two) = link.ends;
            one == selected || two == selected
        });
        let links: BTreeSet<usize> = links.map(|(index, _)| index).collect();
        let ends = links.iter().map(|index| topology.links[*index].ends);
        let mut peers: BTreeSet<usize> = ends.flat_map(|(one, two)| [one, two]).collect();
        peers.insert(selected);
        Self {
            selected,
            links,
            peers,
        }
    }
}

/// The row under the drawing and its names, where [`canvas`] says which links it left out.
fn end(topology: &Topology, layout: &Layout, names: &[(usize, Label)]) -> i32 {
    let ends = names.iter().map(|(at, label)| {
        let link = &topology.links[layout.routes[*at].link];
        label_rows(link, label).end() + 1
    });
    ends.fold(layout.height, i32::max)
}

/// The rows that [`canvas`] draws on.
pub(crate) fn rows(topology: &Topology, layout: &Layout, names: &[(usize, Label)]) -> i32 {
    let note = i32::from(layout.undrawn > 0);
    let hint = alone(topology, layout).map_or(0, |card| hint_row(card) + 1);
    (end(topology, layout, names) + note).max(hint)
}

/// The names on the lines: one for each route of a link of the selected peer.
pub(crate) fn names(
    topology: &Topology,
    layout: &Layout,
    selected: Option<usize>,
) -> Vec<(usize, Label)> {
    let focus = selected.map(|peer| Focus::new(topology, peer));
    focus.map_or_else(Vec::new, |focus| layout.boxes(topology, &focus.links))
}

/// The card of a gossip with 1 peer, which has a hint under it.
fn alone<'layout>(topology: &Topology, layout: &'layout Layout) -> Option<&'layout Card> {
    let card = layout.cards.first();
    card.filter(|_| topology.peers.len() == 1)
}

fn hint_row(card: &Card) -> i32 {
    card.top + card.height + 1
}

pub(crate) fn canvas(
    topology: &Topology,
    layout: &Layout,
    (selected, names): (Option<usize>, &[(usize, Label)]),
) -> Vec<View> {
    let focus = selected.map(|peer| Focus::new(topology, peer));
    let is_dim = |route: &Route| {
        let focus = focus.as_ref();
        focus.is_some_and(|focus| !focus.links.contains(&route.link))
    };
    let mut routes: Vec<&Route> = layout.routes.iter().collect();
    // Lines share cells. The ones of the selected peer go over the others, and so do the ones that
    // move.
    routes.sort_by_key(|route| {
        let is_moving = topology.links[route.link].sender.is_some();
        (!is_dim(route), is_moving)
    });
    // Only what belongs to the selected peer has a color.
    let light = |route: &Route| match (&focus, is_dim(route)) {
        (None, _) => Light::Plain,
        (Some(_), true) => Light::Dim,
        (Some(_), false) => Light::Color,
    };
    // The arms of a cell join within one layer, and the layer above takes the whole cell. So a
    // line of the selected peer shows no arm of another one.
    let layer = |is_above: bool| {
        let wires = routes
            .iter()
            .filter(|route| (light(route) == Light::Color) == is_above);
        let wires = wires.map(|route| wire(route, &topology.links[route.link], light(route)));
        View::wires(wires.collect())
    };
    let mut views = vec![layer(false), layer(true)];
    views.extend(names.iter().map(|(at, label)| {
        let link = &topology.links[layout.routes[*at].link];
        link_label(*label, link)
    }));
    let cards = layout.cards.iter();
    views.extend(cards.map(|card| peer_card(topology, card, focus.as_ref())));
    if layout.undrawn > 0 {
        let told = format!("{} links not drawn", layout.undrawn);
        let place = (0, end(topology, layout, names));
        views.push(at(place, text(Color::BrightBlack, &told)));
    }
    if let Some(card) = alone(topology, layout) {
        let hint = "no peers yet";
        let half = i32::try_from(hint.len() / 2).unwrap_or(0);
        let place = (card.left + card.width / 2 - half, hint_row(card));
        views.push(at(place, text(Color::BrightBlack, hint)));
    }
    views
}

fn at((column, row): (i32, i32), view: View) -> View {
    let props = DivProps {
        position: Position::At(column, row),
        ..DivProps::default()
    };
    View::div(props, vec![view])
}

/// How a line looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Light {
    /// No peer is selected.
    Plain,
    /// It belongs to the selected peer.
    Color,
    /// Another peer is selected.
    Dim,
}

fn computer_icon(computer: Option<Computer>) -> char {
    match computer {
        Some(Computer::Laptop) => '\u{f0322}',
        Some(Computer::Desktop) => '\u{f01c4}',
        Some(Computer::Mini) => '\u{f099f}',
        Some(Computer::Tower) => '\u{f01c5}',
        Some(Computer::Server) => '\u{f048b}',
        None => '\u{f0379}',
    }
}

pub(crate) fn place_icon(place: Place) -> char {
    match place {
        Place::Local => '\u{f0379}',
        Place::Network => '\u{f0317}',
        Place::Internet => '\u{f01e7}',
    }
}

/// The name of the path, and the place when it is known, in a box on its line, with the color of
/// the line.
fn link_label(label: Label, link: &Link) -> View {
    let first = label.left;
    let joint = if label.is_flat {
        Joint::Sides
    } else {
        Joint::Ends(usize::try_from(label.column - first - 1).unwrap_or(0))
    };
    let place = link.place.map(|place| (REACH, place.label()));
    let boxed = name_box(SELECTED, (LINK, link.path.label()), place, joint);
    at((first, label.row - 1), boxed)
}

/// A line that moves shows who works for whom: from the sender to the other end.
fn wire(route: &Route, link: &Link, light: Light) -> Wire {
    let mut points = route.points.clone();
    if link.sender == Some(route.ends.1) {
        points.reverse();
    }
    let (color, dots) = match light {
        Light::Plain => (Color::BrightBlack, Color::White),
        // One color with the card of the peer, so that the card and its links read as one.
        Light::Color => (SELECTED, SELECTED),
        Light::Dim => (Color::BrightBlack, Color::BrightBlack),
    };
    let sender = link.sender.filter(|_| light != Light::Dim);
    Wire {
        points,
        color,
        animation: sender.map(|_| Animation::Dots),
        animation_color: dots,
        dim: Some(light == Light::Dim),
        rounded: true,
        ..Wire::default()
    }
}

/// The icons of agent-statusline for a peer and its model, and more of the same set.
pub(crate) const PEER: char = '\u{f167a}';
/// The pane that a click opens.
pub(crate) const PANE: char = '\u{f03cc}';
const OBSERVER: char = '\u{f0208}';
const HARNESS: char = '\u{f018d}';
const MODEL: char = '\u{f01a7}';
const LINK: char = '\u{f0318}';
/// Of the second line of the box of a connection: the word beside it tells the place.
const REACH: char = '\u{f0352}';
const PING: char = '\u{f0430}';
const QUIET: char = '\u{f04b2}';
pub(crate) const TASKS: char = '\u{f0756}';
pub(crate) const CHAT: char = '\u{f0ede}';

/// The model as a card says it: without the maker of a Claude model, whose room the version needs.
fn card_model(model: &str) -> &str {
    let rest = model.strip_prefix("Claude ").map(str::trim_start);
    rest.filter(|rest| !rest.is_empty()).unwrap_or(model)
}

/// The card of an agent has a row for its harness and one for its model, empty until it tells
/// them.
fn peer_card(topology: &Topology, card: &Card, focus: Option<&Focus>) -> View {
    let peer = &topology.peers[card.peer];
    let is_viewer = card.peer == 0;
    let is_selected = focus.is_some_and(|focus| focus.selected == card.peer);
    let is_dim = focus.is_some_and(|focus| !focus.peers.contains(&card.peer));
    let title = topology.is_namesake(card.peer).then(|| peer.key.clone());
    // Some terminals make a dark gray text lighter, so that it is easy to read. They do not do that
    // to a light text that is dim.
    let color = Color::White;
    let border = if is_selected {
        SELECTED
    } else if is_dim {
        Color::BrightBlack
    } else if is_viewer && focus.is_none() {
        // Beside a selected card, a card in a color of its own looks selected too.
        Color::BrightBlue
    } else if peer.quiet.is_some() {
        Color::BrightYellow
    } else {
        color
    };
    let props = DivProps {
        position: Position::At(card.left, card.top),
        width: u16::try_from(card.width).ok(),
        height: u16::try_from(card.height).ok(),
        // A color behind the selected card has to fill whole cells, so it cannot have round corners.
        border: Border::Round,
        border_fg: border,
        fg: color,
        attrs: if is_dim { Attrs::DIM } else { Attrs::NONE },
        title,
        padding: SIDES,
        // The icons are in one column.
        align_items: AlignItems::FlexStart,
        ..DivProps::default()
    };
    // The icon is dim, so that the text stands out.
    let line = |icon: char, value: View| {
        let color = if is_dim { Color::BrightBlack } else { color };
        let icon = styled(color, Attrs::DIM, &icon.to_string());
        row(1, vec![icon, flexible(vec![value])])
    };
    let plain = |icon: char, value: &str| line(icon, text(color, value));
    let mut nickname = line(
        PEER,
        styled(color, Attrs::BOLD, &format!("<{}>", peer.nickname)),
    );
    // A row with a dim icon at its right end.
    let ended = |start: View, icon: char| {
        let inner = DivProps {
            flex_direction: FlexDirection::Row,
            gap: 1,
            // The whole row, so that the icon is at its right end.
            width: u16::try_from(card.width - CARD_SIDES).ok(),
            ..DivProps::default()
        };
        let color = if is_dim { Color::BrightBlack } else { color };
        let icon = styled(color, Attrs::DIM, &icon.to_string());
        View::div(inner, vec![flexible(vec![start]), icon])
    };
    if peer.open_pane().is_some() {
        nickname = ended(nickname, PANE);
    }
    let mut rows = vec![nickname];
    if peer.is_observer {
        rows.push(plain(OBSERVER, "observer"));
    } else {
        let model = peer.model.as_deref().map(card_model);
        for (icon, told) in [(HARNESS, peer.harness.as_deref()), (MODEL, model)] {
            let blank = || text(color, " ");
            rows.push(told.map_or_else(blank, |told| plain(icon, told)));
        }
    }
    // This screen has no round trip to itself.
    if !is_viewer {
        let mut told = if peer.quiet.is_some() {
            // In a dim card nothing stands out.
            let yellow = if is_dim { color } else { Color::BrightYellow };
            line(QUIET, text(yellow, &status(peer)))
        } else {
            plain(PING, &status(peer))
        };
        if let Some(computer) = shown_computer(peer) {
            told = ended(told, computer_icon(Some(computer)));
        }
        rows.push(told);
    }
    if let Some(percent) = topology.progress(card.peer) {
        rows.push(plain(TASKS, &dots(percent)));
    }
    View::div(props, rows)
}

/// The ping of a peer, or for how long it is quiet.
pub(crate) fn status(peer: &Peer) -> String {
    match (peer.quiet, peer.ping) {
        // No longer a text than a card holds.
        (Some(quiet), _) => format!("quiet {}", span(quiet.min(99 * 3600))),
        (None, Some(ping)) => format!("{}ms", ping.clamp(0, 99_999)),
        // It joined a moment ago.
        (None, None) => "–".to_owned(),
    }
}

/// A span of time, such as `42s`, `3m` or `2h`.
pub(crate) fn span(seconds: i32) -> String {
    match seconds {
        ..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

#[cfg(test)]
mod tests {
    use crate::graph::card_model;

    #[test]
    fn only_a_maker_before_another_word_leaves_the_name_of_a_model() {
        for (told, shown) in [
            ("Claude Opus 5.6", "Opus 5.6"),
            ("Claude Sonnet 5.6", "Sonnet 5.6"),
            ("Claude Haiku 5.5", "Haiku 5.5"),
            ("Claude Fable 5.2", "Fable 5.2"),
            ("Claude", "Claude"),
            ("Claude ", "Claude "),
            ("Claudette 2", "Claudette 2"),
            ("claude-opus-5-6", "claude-opus-5-6"),
            ("gpt-5 Claude ", "gpt-5 Claude "),
        ] {
            assert_eq!(card_model(told), shown, "{told:?}");
        }
    }
}
