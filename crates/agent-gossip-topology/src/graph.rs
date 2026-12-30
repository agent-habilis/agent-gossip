//! The peers and the lines between them.

use std::collections::BTreeSet;

use visage_tui::{AlignItems, Animation, Attrs, Border, Color, DivProps, Position, View, Wire};

use crate::layout::{Card, Layout, Route, label_columns};
use crate::panels::{SIDES, dots};
use crate::topology::{Link, Path, Peer, Topology};
use crate::widgets::{BOX_ROWS, Joint, SELECTED, flexible, name_box, row, styled, text};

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

pub(crate) fn canvas(topology: &Topology, layout: &Layout, selected: Option<usize>) -> Vec<View> {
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
    let wires = routes.iter().map(|route| {
        let link = &topology.links[route.link];
        wire(route, link, light(route))
    });
    let mut views = vec![View::wires(wires.collect())];
    for route in &layout.routes {
        let link = &topology.links[route.link];
        views.push(link_label(route, link, light(route)));
    }
    let cards = layout.cards.iter();
    views.extend(cards.map(|card| peer_card(topology, card, focus.as_ref())));
    if let ([card], [_]) = (layout.cards.as_slice(), topology.peers.as_slice()) {
        let hint = "no peers yet";
        let half = i32::try_from(hint.len() / 2).unwrap_or(0);
        let place = (
            card.left + card.width / 2 - half,
            card.top + card.height + 1,
        );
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

fn path_color(path: Path) -> Color {
    match path {
        Path::Ip => Color::Green,
        Path::Webrtc => Color::Cyan,
        Path::Relay | Path::IpRelay => Color::Yellow,
    }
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

/// The name of the path, in a box on its line.
fn link_label(route: &Route, link: &Link, light: Light) -> View {
    let path = link.path;
    let label = route.label;
    let (color, attrs) = match light {
        Light::Plain => (Color::BrightBlack, Attrs::NONE),
        Light::Color => (path_color(path), Attrs::NONE),
        // As the text of a card.
        Light::Dim => (Color::White, Attrs::DIM),
    };
    let first = label_columns(path, label.column).start;
    // The box is part of the line, so it has its color.
    let border = match light {
        Light::Plain => (Color::BrightBlack, Attrs::NONE),
        Light::Color => (path_color(path), Attrs::NONE),
        Light::Dim => (Color::BrightBlack, Attrs::DIM),
    };
    // As the icon of a card, unless the box has the color of its line.
    let icon = match light {
        Light::Plain => Color::White,
        Light::Color => path_color(path),
        Light::Dim => Color::BrightBlack,
    };
    let joint = if label.is_flat {
        Joint::Sides
    } else {
        Joint::Ends(usize::try_from(label.column - first - 1).unwrap_or(0))
    };
    let boxed = name_box(border, (icon, LINK), (color, attrs, path.label()), joint);
    at((first, label.row - BOX_ROWS / 2), boxed)
}

/// A line that moves shows who works for whom: from the sender to the other end.
fn wire(route: &Route, link: &Link, light: Light) -> Wire {
    let mut points = route.points.clone();
    if link.sender == Some(route.ends.1) {
        points.reverse();
    }
    let (color, dots) = match light {
        Light::Plain => (Color::BrightBlack, Color::White),
        Light::Color => (path_color(link.path), path_color(link.path)),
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
const OBSERVER: char = '\u{f0208}';
const HARNESS: char = '\u{f018d}';
const MODEL: char = '\u{f01a7}';
const LINK: char = '\u{f0318}';
const PING: char = '\u{f0430}';
const QUIET: char = '\u{f04b2}';
pub(crate) const TASKS: char = '\u{f0756}';
pub(crate) const CHAT: char = '\u{f0ede}';

/// The rows of a card are the same for each peer. One with an open task has one more, with the
/// progress.
fn peer_card(topology: &Topology, card: &Card, focus: Option<&Focus>) -> View {
    let peer = &topology.peers[card.peer];
    let is_observer = card.peer == 0;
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
    } else if is_observer {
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
    let optional =
        |icon: char, value: &Option<String>| plain(icon, value.as_deref().unwrap_or("–"));
    let nickname = line(
        PEER,
        styled(color, Attrs::BOLD, &format!("<{}>", peer.nickname)),
    );
    let mut rows = if is_observer {
        vec![nickname, plain(OBSERVER, "observer")]
    } else {
        let status = if peer.quiet.is_some() {
            // In a dim card nothing stands out.
            let yellow = if is_dim { color } else { Color::BrightYellow };
            line(QUIET, text(yellow, &status(peer)))
        } else {
            plain(PING, &status(peer))
        };
        vec![
            nickname,
            optional(HARNESS, &peer.harness),
            optional(MODEL, &peer.model),
            status,
        ]
    };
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
