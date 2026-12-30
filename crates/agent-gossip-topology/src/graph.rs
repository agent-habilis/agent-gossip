//! The peers and the lines between them.

use std::collections::BTreeSet;

use visage_tui::{
    AlignItems, Animation, Attrs, Border, Color, DivProps, JustifyContent, Position, View, Wire,
};

use crate::layout::{Card, Layout, Route, label_columns};
use crate::model::{Link, Path, Peer, Topology};
use crate::panels::SIDES;
use crate::widgets::{SELECTED, styled, text};

/// What belongs to the selected peer: its links, and the way from the observer to it. All else is dim,
/// so that only this stands out.
struct Focus {
    selected: usize,
    links: BTreeSet<usize>,
    peers: BTreeSet<usize>,
}

impl Focus {
    fn new(topology: &Topology, selected: usize) -> Self {
        let route = topology.route(0, selected);
        let is_hop = |(one, two): (usize, usize)| {
            let mut hops = route.windows(2);
            hops.any(|hop| (hop[0], hop[1]) == (one, two) || (hop[1], hop[0]) == (one, two))
        };
        let links = topology.links.iter().enumerate().filter(|(_, link)| {
            let (one, two) = link.ends;
            one == selected || two == selected || is_hop(link.ends)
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
        views.extend(link_label(route, link, light(route)));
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
        Path::Unknown => Color::Red,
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

/// The name of the path, on its line.
fn link_label(route: &Route, link: &Link, light: Light) -> Option<View> {
    let path = link.path;
    let (column, row) = route.label?;
    let (color, attrs) = match light {
        Light::Plain => (Color::BrightBlack, Attrs::NONE),
        Light::Color => (path_color(path), Attrs::NONE),
        Light::Dim => (Color::BrightBlack, Attrs::DIM),
    };
    let first = label_columns(Some(path), column).start;
    Some(at((first, row), styled(color, attrs, path.label())))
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
        ..Wire::default()
    }
}

/// The rows of a card are the same for each peer, so that all cards have one size.
fn peer_card(topology: &Topology, card: &Card, focus: Option<&Focus>) -> View {
    let peer = &topology.peers[card.peer];
    let is_observer = card.peer == 0;
    let is_selected = focus.is_some_and(|focus| focus.selected == card.peer);
    let is_dim = focus.is_some_and(|focus| !focus.peers.contains(&card.peer));
    let title = topology.is_namesake(card.peer).then(|| peer.key.clone());
    let color = if is_selected {
        Color::Black
    } else if is_dim || peer.quiet.is_some() {
        Color::BrightBlack
    } else if is_observer {
        // As the border of the topology box: all that is in it comes from this node.
        Color::BrightYellow
    } else {
        Color::White
    };
    let props = DivProps {
        position: Position::At(card.left, card.top),
        width: u16::try_from(card.width).ok(),
        height: u16::try_from(card.height).ok(),
        border: if is_observer || is_selected {
            Border::Bold
        } else {
            Border::Round
        },
        // The selected card is one block of its color.
        border_fg: if is_selected { SELECTED } else { color },
        fg: color,
        bg: if is_selected {
            SELECTED
        } else {
            Color::Inherit
        },
        attrs: if is_dim { Attrs::DIM } else { Attrs::NONE },
        title,
        padding: SIDES,
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        ..DivProps::default()
    };
    // In the selected card all is black, and in a dim one nothing stands out.
    let or_plain = |other: Color| {
        if is_selected || is_dim { color } else { other }
    };
    let optional = |value: &Option<String>| {
        let value = value.as_deref().unwrap_or("–");
        text(or_plain(Color::BrightBlack), value)
    };
    let status_color = match (peer.quiet, peer.ping) {
        (Some(_), _) => Color::Yellow,
        (None, Some(_)) => Color::White,
        (None, None) => Color::BrightBlack,
    };
    let nickname = styled(color, Attrs::BOLD, &format!("<{}>", peer.nickname));
    let rows = if is_observer {
        vec![nickname, text(color, "observer")]
    } else {
        vec![
            nickname,
            optional(&peer.harness),
            optional(&peer.model),
            text(or_plain(status_color), &status(peer)),
        ]
    };
    View::div(props, rows)
}

/// The ping of a peer, or for how long it is quiet.
pub(crate) fn status(peer: &Peer) -> String {
    match (peer.quiet, peer.ping) {
        (Some(quiet), _) => format!("quiet {}", span(quiet)),
        (None, Some(ping)) => format!("{}ms", ping.clamp(0, 9999)),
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
