use crate::pane::Pane;
use crate::source::Source;
use crate::topology::{
    Actor, Computer, Event, EventKind, Link, Path, Peer, Place, Snapshot, Task, TaskState, Topology,
};

/// The steps of the story, one for each second of it. Then it starts again.
pub(crate) const LENGTH: i32 = 160;
/// How many peers each gossip of the mock has.
pub(crate) const SIZES: [usize; 4] = [9, 20, 3, 1];

/// The nickname, harness and model. An empty one is not published.
type PeerRow = (&'static str, &'static str, &'static str);

const PEERS: [PeerRow; 20] = [
    ("amber-fox", "", ""),
    ("quiet-river", "Claude Code", "Claude Sonnet 5.6"),
    ("bold-cedar", "Codex", "gpt-5"),
    ("misty-owl", "Claude Code", "Claude Opus 5.6"),
    ("swift-wren", "pi", "Claude Sonnet 5.6"),
    ("calm-otter", "Claude Code", "Claude Haiku 5.5"),
    ("lucky-pine", "Codex", "gpt-5"),
    ("dusty-lark", "Claude Code", "Claude Fable 5.2"),
    ("green-heron", "", ""),
    ("sunny-moth", "Claude Code", "Claude Sonnet 5.6"),
    ("brave-elk", "Codex", "gpt-5"),
    ("silver-carp", "pi", "Claude Haiku 5.5"),
    ("rapid-finch", "Claude Code", "Claude Sonnet 5.6"),
    ("gentle-yak", "Claude Code", "Claude Sonnet 5.6"),
    ("proud-ibis", "Claude Code", "Claude Opus 5.6"),
    ("tiny-gecko", "pi", "Claude Haiku 5.5"),
    ("dusty-lark", "Codex", "gpt-5"),
    ("noble-crab", "Claude Code", "Claude Sonnet 5.6"),
    ("loud-robin", "Claude Code", "Claude Haiku 5.5"),
    ("pale-birch", "pi", "Claude Sonnet 5.6"),
];
/// The step at which the last peer of a gossip of more than three joins.
const LATE: i32 = 10;

const LINKS: [(usize, usize, Path); 28] = [
    (0, 1, Path::Udp),
    (0, 2, Path::Webrtc),
    (0, 3, Path::Udp),
    (0, 4, Path::Relay),
    (1, 2, Path::Udp),
    (1, 5, Path::Udp),
    (2, 6, Path::Webrtc),
    (3, 4, Path::Relay),
    (4, 5, Path::Udp),
    (4, 7, Path::Webrtc),
    (6, 7, Path::Udp),
    (7, 8, Path::Relay),
    (0, 9, Path::Webrtc),
    (9, 10, Path::Udp),
    (9, 11, Path::Webrtc),
    (10, 11, Path::Udp),
    (3, 12, Path::Udp),
    (12, 13, Path::Relay),
    (13, 14, Path::Webrtc),
    (5, 14, Path::Udp),
    (8, 15, Path::Webrtc),
    (15, 16, Path::Udp),
    (6, 16, Path::Relay),
    (10, 17, Path::Udp),
    (17, 18, Path::Udp),
    (18, 19, Path::Webrtc),
    (12, 19, Path::Udp),
    (2, 13, Path::Relay),
];

/// The kind and the network of each computer of the mock.
const COMPUTERS: [(Option<Computer>, u8); 5] = [
    (Some(Computer::Laptop), 0),
    (Some(Computer::Mini), 0),
    (Some(Computer::Server), 1),
    (Some(Computer::Tower), 0),
    // One that does not tell its kind.
    (None, 1),
];
/// The computer that each peer runs on, by index in [`COMPUTERS`].
const RUNS_ON: [usize; 20] = [0, 0, 0, 1, 2, 1, 3, 2, 4, 4, 4, 1, 3, 2, 0, 3, 2, 1, 3, 4];
/// The connection whose place is not known.
const NO_PLACE: (usize, usize) = (1, 5);

/// The sender, the receiver, the label, the first step, the last one, and how each task
/// ends.
type TaskRow = (usize, usize, &'static str, i32, i32, TaskState);

const TASKS: [TaskRow; 13] = [
    (1, 5, "parse the task legs", 2, 42, TaskState::Done),
    (1, 2, "fix the relay fallback", 6, 76, TaskState::Done),
    (2, 6, "review PR 148", 10, 38, TaskState::Done),
    (4, 3, "choose the edge routing", 16, 56, TaskState::Done),
    (1, 4, "test on the gpu box", 20, 62, TaskState::Failed),
    (3, 4, "render the graph", 24, 88, TaskState::Done),
    (2, 1, "store progress per task", 46, 91, TaskState::Done),
    (7, 6, "answer the review", 58, 88, TaskState::Done),
    (5, 7, "advise on the layout", 70, 122, TaskState::Done),
    (4, 3, "review the relay fix", 82, 128, TaskState::Done),
    (1, 2, "write the manual", 96, 144, TaskState::Done),
    (2, 6, "write the changeset", 110, 132, TaskState::Canceled),
    (5, 1, "explain the failure", 124, 158, TaskState::Done),
];
/// How long a task waits for its worker.
const PICKUP: i32 = 3;
/// The label of a task, why it does not go on, and the steps in which it does not.
const STOPS: [(&str, TaskState, i32, i32); 6] = [
    ("review PR 148", TaskState::Result, 30, 38),
    ("choose the edge routing", TaskState::WaitingUser, 30, 40),
    ("fix the relay fallback", TaskState::Question, 35, 60),
    ("render the graph", TaskState::Overdue, 54, 66),
    ("write the manual", TaskState::Parked, 108, 118),
    ("review the relay fix", TaskState::Result, 120, 128),
];

/// The step, the peer, and the text of each message.
const MESSAGES: [(i32, usize, &str); 7] = [
    (4, 3, "I take the reviews"),
    (20, 1, "the parser reads all legs of a task now"),
    (39, 4, "does a relay link count as direct?"),
    (41, 1, "yes, it is a direct connection too"),
    (66, 7, "the build server is slow today"),
    (92, 2, "the fallback works on 3 hosts"),
    (130, 3, "all reviews are done"),
];

/// The peers that are silent for some steps.
const SILENCES: [(usize, i32, i32); 2] = [(4, 44, 66), (8, 50, 110)];
/// The steps in which the daemon does not answer.
const LOSS: (i32, i32) = (146, 153);
/// Links that change: the peer, the step, and the path from then on.
const CHANGES: [(usize, i32, Option<Path>); 3] = [
    // Not connected yet.
    (3, 0, None),
    (3, 3, Some(Path::Udp)),
    // Over the relay from the start, until it finds a direct way.
    (4, 72, Some(Path::Udp)),
];

/// The ticks of the screen in one step.
const STEP: i32 = 4;

/// A made-up gossip that goes through a story, and starts it again at its end.
#[derive(Debug, Default)]
pub struct Mock {
    ticks: i32,
    step: i32,
    /// The index in [`SIZES`].
    size: usize,
}

impl Mock {
    /// The gossip at this moment of the story.
    #[must_use]
    pub fn topology(&self) -> Topology {
        at(self.step, SIZES[self.size])
    }
}

impl Source for Mock {
    fn poll(&mut self) -> Option<Topology> {
        self.ticks = (self.ticks + 1) % STEP;
        if self.ticks != 0 {
            return None;
        }
        self.step = (self.step + 1) % LENGTH;
        Some(self.topology())
    }

    fn switches(&self) -> bool {
        true
    }

    fn switch(&mut self) -> Option<Topology> {
        self.size = (self.size + 1) % SIZES.len();
        Some(self.topology())
    }
}

fn mock_pane(place: usize) -> Option<Pane> {
    Pane::parse(&format!("block:00000000-0000-7000-8000-{place:012}"))
}

pub(crate) fn at(step: i32, size: usize) -> Topology {
    if (LOSS.0..LOSS.1).contains(&step) {
        let mut topology = gossip(LOSS.0 - 1, size);
        topology.lose(step - LOSS.0 + 1);
        return topology;
    }
    gossip(step, size)
}

fn gossip(step: i32, size: usize) -> Topology {
    let is_late = |peer: usize| size > 3 && peer + 1 == size;
    let count = if is_late(size - 1) && step < LATE {
        size - 1
    } else {
        size
    };
    let optional = |value: &str| (!value.is_empty()).then(|| value.to_owned());
    let peers = PEERS[..count].iter().zip(0..);
    let peers = peers.map(|(&(nickname, harness, model), place)| Peer {
        nickname: nickname.to_owned(),
        key: format!("{:04x}", (place + 3) * 7919 % 0xffff),
        is_observer: place == 0,
        harness: optional(harness),
        model: optional(model),
        // Every other agent runs in a pane, so that a screen shows both kinds of card.
        pane: (place % 2 == 1).then(|| mock_pane(place)).flatten(),
        computer: COMPUTERS[RUNS_ON[place]].0,
        reports_tasks: true,
        quiet: silence(place, step),
        ping: None,
    });
    let peers: Vec<Peer> = peers.collect();
    let links = LINKS
        .iter()
        .filter(|(one, two, _)| *one < count && *two < count);
    let links = links.filter_map(|&(one, two, path)| {
        let path = if one == 0 {
            path_at(step, two, path)?
        } else {
            path
        };
        Some(Link {
            ends: (one, two),
            path,
            place: place_of(one, two),
            sender: None,
        })
    });
    let links = links.collect();
    let snapshot = Snapshot {
        gossip: "misty-harbor".to_owned(),
        visibility: Some(reach_of(size)),
        peers,
        links,
        tasks: tasks(step, count),
        log: log(step, size, count),
    };
    let mut topology = Topology::new(snapshot).expect("the story names only the peers it has");
    topology.mark_flow();
    ping(&mut topology, step);
    topology
}

fn place_of(one: usize, two: usize) -> Option<Place> {
    let (first, second) = (RUNS_ON[one], RUNS_ON[two]);
    ((one, two) != NO_PLACE).then(|| {
        if first == second {
            Place::Local
        } else if COMPUTERS[first].1 == COMPUTERS[second].1 {
            Place::Network
        } else {
            Place::Internet
        }
    })
}

/// How far a gossip of `size` peers can be found: as far as its computers are apart.
fn reach_of(size: usize) -> Place {
    let computers = RUNS_ON[..size].iter().map(|&at| (at, COMPUTERS[at].1));
    let (first, network) = (RUNS_ON[0], COMPUTERS[RUNS_ON[0]].1);
    if computers.clone().all(|(at, _)| at == first) {
        Place::Local
    } else if computers.clone().all(|(_, other)| other == network) {
        Place::Network
    } else {
        Place::Internet
    }
}

/// For how long the peer at `place` is silent.
fn silence(place: usize, step: i32) -> Option<i32> {
    let mut silences = SILENCES.iter();
    let found = silences.find(|(peer, from, to)| *peer == place && (*from..*to).contains(&step));
    found.map(|(_, from, _)| step - from)
}

fn path_at(step: i32, peer: usize, path: Path) -> Option<Path> {
    let mut changes = CHANGES.iter().rev();
    let last = changes.find(|(who, from, _)| *who == peer && *from <= step);
    last.map_or(Some(path), |(_, _, path)| *path)
}

fn latency(path: Path, peer: usize, step: i32) -> i32 {
    let base = match path {
        Path::Udp => 6,
        Path::Webrtc => 31,
        Path::Multihop => 48,
        Path::Relay => 92,
    };
    // Changes every third step, by up to a third.
    let peer = i32::try_from(peer).unwrap_or(0);
    base + (step / 3 * 7 + peer * 5) % (base / 3 + 2)
}

/// A peer behind others answers through them, and each link between them takes some time too.
fn ping(topology: &mut Topology, step: i32) {
    const HOP: i32 = 14;
    for peer in 1..topology.peers.len() {
        let route = topology.route(0, peer);
        let (Some(&first), None) = (route.get(1), topology.peers[peer].quiet) else {
            continue;
        };
        let mut links = topology.links.iter();
        let path = links
            .find(|link| link.ends == (0, first))
            .map(|link| link.path);
        let direct = path.map(|path| latency(path, first, step));
        let hops = i32::try_from(route.len()).unwrap_or(2) - 2;
        topology.peers[peer].ping = direct.map(|direct| direct + hops * HOP);
    }
}

fn stop(label: &str, step: i32) -> Option<TaskState> {
    let mut stops = STOPS.iter();
    let found = stops.find(|(task, _, from, to)| *task == label && (*from..*to).contains(&step));
    found.map(|(_, state, ..)| *state)
}

fn tasks(step: i32, count: usize) -> Vec<Task> {
    let started = TASKS
        .iter()
        .filter(|(from, to, _, start, ..)| *start <= step && *from < count && *to < count);
    let tasks = started.rev().map(|&(from, to, label, start, end, last)| {
        // The steps with work in them, up to one step.
        let work = |until: i32| {
            let steps = (start + PICKUP..until).filter(|at| stop(label, *at).is_none());
            i32::try_from(steps.count()).unwrap_or(0)
        };
        let state = if step >= end {
            last
        } else if step < start + PICKUP {
            TaskState::Waiting
        } else {
            stop(label, step).unwrap_or(TaskState::Working)
        };
        Task {
            label: label.to_owned(),
            sender: from,
            worker: to,
            state,
            percent: Some(work(step.min(end)) * 100 / work(end).max(1)),
            age: Some(step.min(end) - start),
        }
    });
    // The newest first, and the sort keeps that order in each part.
    let mut tasks: Vec<Task> = tasks.collect();
    tasks.sort_by_key(|task| (!task.state.needs_attention(), !task.state.is_open()));
    tasks
}

/// The step, the kind, the peer, the other end of a task, the action and the detail.
type EventRow = (i32, EventKind, usize, Option<usize>, &'static str, String);

fn log(step: i32, size: usize, count: usize) -> Vec<Event> {
    let mut events: Vec<EventRow> = Vec::new();
    let mut add = |at, kind, peer, action, detail: &str| {
        events.push((at, kind, peer, None, action, detail.to_owned()));
    };
    for peer in 1..size {
        let at = if size > 3 && peer + 1 == size {
            LATE
        } else {
            0
        };
        add(at, EventKind::Presence, peer, "joined", "");
    }
    for (at, peer, text) in MESSAGES {
        add(at, EventKind::Message, peer, "says", text);
    }
    for (peer, from, to) in SILENCES {
        add(from, EventKind::Problem, peer, "quiet", "");
        add(to, EventKind::Presence, peer, "back", "");
    }
    for (peer, at, path) in CHANGES {
        // A link that is not there has no path to tell of.
        if let Some(path) = path {
            add(at, EventKind::Link, peer, "path", path.label());
        }
    }
    for (from, to, label, start, end, last) in TASKS {
        // A log line names the peer that acts: the sender first, and then the worker.
        let mut task = |at, kind, peer, action| {
            let other = if peer == from { to } else { from };
            events.push((at, kind, peer, Some(other), action, label.to_owned()));
        };
        task(start, EventKind::Task, from, "sent");
        task(start + PICKUP, EventKind::Task, to, "started");
        for (_, state, at, until) in STOPS.iter().filter(|(stopped, ..)| *stopped == label) {
            let (action, next, then) = match state {
                TaskState::Question => ("asks", from, "answered"),
                TaskState::Result => ("result", from, "approved"),
                TaskState::WaitingUser => ("asks user", to, "goes on"),
                TaskState::Parked => ("parked", to, "goes on"),
                TaskState::Overdue
                | TaskState::Waiting
                | TaskState::Working
                | TaskState::Done
                | TaskState::Failed
                | TaskState::Canceled => ("overdue", to, "goes on"),
            };
            task(*at, EventKind::Problem, to, action);
            task(*until, EventKind::Task, next, then);
        }
        match last {
            TaskState::Failed => task(end, EventKind::Problem, to, "failed"),
            TaskState::Canceled => task(end, EventKind::Task, from, "canceled"),
            TaskState::Done
            | TaskState::Waiting
            | TaskState::Working
            | TaskState::Question
            | TaskState::Result
            | TaskState::WaitingUser
            | TaskState::Parked
            | TaskState::Overdue => task(end, EventKind::Task, to, "done"),
        }
    }
    events.retain(|(at, _, peer, other, ..)| {
        *at <= step && *peer < count && other.is_none_or(|other| other < count)
    });
    events.sort_by_key(|(at, ..)| *at);
    let events = events
        .into_iter()
        .map(|(at, kind, peer, other, action, detail)| Event {
            time: format!("14:{:02}:{:02}", 2 + at / 60, at % 60),
            kind,
            actor: Actor::Peer(peer),
            other,
            action,
            detail,
        });
    events.collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{LENGTH, SIZES, at};
    use crate::topology::{Task, Topology};

    /// The links on the way of `task`, each from its lower peer.
    fn hops_of(topology: &Topology, task: &Task) -> Vec<(usize, usize)> {
        let route = topology.route(task.sender, task.worker);
        assert!(route.len() > 1, "no way for {task:?}");
        let hops = route.windows(2);
        hops.map(|hop| (hop[0].min(hop[1]), hop[0].max(hop[1])))
            .collect()
    }

    #[test]
    fn a_link_flows_exactly_while_it_is_on_the_way_of_an_open_task() {
        for size in SIZES {
            for step in 0..LENGTH {
                let topology = at(step, size);
                let mut expected = BTreeSet::new();
                let open = topology.tasks.iter().filter(|task| task.state.is_open());
                expected.extend(open.flat_map(|task| hops_of(&topology, task)));
                // With no daemon nothing flows.
                expected.retain(|_| topology.lost.is_none());
                let flowing = topology.links.iter().filter(|link| link.sender.is_some());
                let flowing: BTreeSet<_> = flowing.map(|link| link.ends).collect();
                assert_eq!(flowing, expected, "{size} peers at step {step}");
            }
        }
    }

    #[test]
    fn every_index_in_the_story_is_a_peer() {
        for size in SIZES {
            for step in 0..LENGTH {
                let topology = at(step, size);
                let count = topology.peers.len();
                let is_agent = |peer: usize| (1..count).contains(&peer);
                let mut tasks = topology.tasks.iter();
                assert!(
                    tasks.all(|task| is_agent(task.sender) && is_agent(task.worker)),
                    "a task goes between agents, never the observer: {size} at {step}"
                );
                assert!(
                    topology
                        .log
                        .iter()
                        .all(|event| event.actor.peer().is_some_and(is_agent)),
                    "only an agent writes a log line: {size} at {step}"
                );
            }
        }
    }
}
