use std::cmp::Reverse;
use std::collections::{HashSet, VecDeque};
use std::{error, fmt};

use crate::pane::Pane;

/// What the data of a direct connection goes over now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Path {
    /// A direct address.
    Udp,
    /// A WebRTC data channel.
    Webrtc,
    /// Through other members, beside a direct path that is open and not used.
    Multihop,
    /// Through a relay server.
    Relay,
}

impl Path {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Webrtc => "webrtc",
            Self::Multihop => "multihop",
            Self::Relay => "relay",
        }
    }
}

/// How far something reaches: between the two ends of a connection, or from a gossip to the ones
/// that can find it. The order is the nearest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// On one computer.
    Local,
    /// On one network.
    Network,
    /// On two networks.
    Internet,
}

impl Place {
    /// The word for it, on the screen and in the state file of a daemon.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Network => "network",
            Self::Internet => "internet",
        }
    }
}

/// The kind of a computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Computer {
    /// One with its screen, to carry.
    Laptop,
    /// One on a desk, with its screen or for a large one.
    Desktop,
    /// A small box with no screen of its own.
    Mini,
    /// One in a tall case.
    Tower,
    /// One with no screen of its own.
    Server,
}

impl Computer {
    /// The word for it in the state file of a daemon.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Laptop => "laptop",
            Self::Desktop => "desktop",
            Self::Mini => "mini",
            Self::Tower => "tower",
            Self::Server => "server",
        }
    }
}

/// All spans of time are in seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// The name that it chose.
    pub nickname: String,
    /// The start of the public key. It tells apart two peers with one nickname.
    pub key: String,
    /// Whether it only watches the gossip, as a dashboard does. It runs no agent.
    pub is_observer: bool,
    /// The program that runs its agent.
    pub harness: Option<String>,
    /// The model of its agent.
    pub model: Option<String>,
    /// The pane of its agent, when this screen can show it.
    pub pane: Option<Pane>,
    /// The kind of the computer that it runs on, when it tells.
    pub computer: Option<Computer>,
    /// A peer that does not answer does not tell its tasks, so the tasks that are listed can miss
    /// some of its own.
    pub reports_tasks: bool,
    /// The time since the last sign of life, when that is too long ago.
    pub quiet: Option<i32>,
    /// The last round trip from the observer to it, in milliseconds. A quiet peer has none.
    pub ping: Option<i32>,
}

impl Peer {
    /// The pane that the screen offers to show. An observer runs no agent, so it has none.
    pub(crate) fn open_pane(&self) -> Option<Pane> {
        self.pane.filter(|_| !self.is_observer)
    }
}

/// A direct connection between two peers, by index. One of the observer carries the messages of
/// others too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    /// The two peers.
    pub ends: (usize, usize),
    /// How the two reach each other.
    pub path: Path,
    /// How far apart the two are, when it is known.
    pub place: Option<Place>,
    /// The end that an open task comes from. The task may go on to a peer behind the other end.
    pub sender: Option<usize>,
}

/// What a source knows about a gossip at one moment. [`Topology::new`] checks it.
///
/// The peer at index 0 is the observer: the node of this dashboard. It has no agent, so it takes no
/// part in a task. It forwards like any member, so a message may go through it. A link, a task and
/// an event name their peers by their index in `peers`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The name of the gossip.
    pub gossip: String,
    /// How far the gossip can be found, when it is known.
    pub visibility: Option<Place>,
    /// The observer first.
    pub peers: Vec<Peer>,
    /// The direct connections.
    pub links: Vec<Link>,
    /// The tasks between all peers, the ones to look at first.
    pub tasks: Vec<Task>,
    /// What happened in the gossip, the newest last. The screen keeps only the last snapshot, so
    /// the source bounds it.
    pub log: Vec<Event>,
}

/// Why a [`Snapshot`] is no topology.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidSnapshot {
    /// It has no peer, so no observer.
    NoObserver,
    /// A link, a task or an event names an index with no peer.
    UnknownPeer(usize),
    /// A link has the same peer at both ends.
    SelfLink(usize),
    /// Two peers have the same key, so the screen cannot tell them apart.
    RepeatedKey(String),
}

impl fmt::Display for InvalidSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoObserver => formatter.write_str("the snapshot has no observer"),
            Self::UnknownPeer(index) => write!(formatter, "no peer has the index {index}"),
            Self::SelfLink(index) => write!(formatter, "a link joins the peer {index} to itself"),
            Self::RepeatedKey(key) => write!(formatter, "two peers have the key {key}"),
        }
    }
}

impl error::Error for InvalidSnapshot {}

/// A checked [`Snapshot`], as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topology {
    pub(crate) gossip: String,
    pub(crate) visibility: Option<Place>,
    pub(crate) peers: Vec<Peer>,
    pub(crate) links: Vec<Link>,
    pub(crate) tasks: Vec<Task>,
    pub(crate) log: Vec<Event>,
    /// The time since the daemon stopped to answer. All else is from before that.
    pub(crate) lost: Option<i32>,
}

impl Topology {
    /// # Errors
    ///
    /// When the parts of `snapshot` do not agree.
    pub fn new(snapshot: Snapshot) -> Result<Self, InvalidSnapshot> {
        let Snapshot {
            gossip,
            visibility,
            peers,
            links,
            tasks,
            log,
        } = snapshot;
        if peers.is_empty() {
            return Err(InvalidSnapshot::NoObserver);
        }
        let mut keys = HashSet::new();
        if let Some(peer) = peers.iter().find(|peer| !keys.insert(&peer.key)) {
            return Err(InvalidSnapshot::RepeatedKey(peer.key.clone()));
        }
        if let Some(link) = links.iter().find(|link| link.ends.0 == link.ends.1) {
            return Err(InvalidSnapshot::SelfLink(link.ends.0));
        }
        let ends = links
            .iter()
            .flat_map(|link| [Some(link.ends.0), Some(link.ends.1), link.sender]);
        let workers = tasks
            .iter()
            .flat_map(|task| [Some(task.sender), Some(task.worker)]);
        let actors = log
            .iter()
            .flat_map(|event| [event.actor.peer(), event.other]);
        let mut named = ends.chain(workers).chain(actors).flatten();
        if let Some(index) = named.find(|index| *index >= peers.len()) {
            return Err(InvalidSnapshot::UnknownPeer(index));
        }
        Ok(Self {
            gossip,
            visibility,
            peers,
            links,
            tasks,
            log,
            lost: None,
        })
    }

    /// Marks the links on the way of each open task, with the end that it comes from. Where two
    /// tasks share a link, the newer one wins.
    pub fn mark_flow(&mut self) {
        let mut open: Vec<&Task> = self.tasks.iter().collect();
        open.retain(|task| task.state.is_open());
        open.sort_by_key(|task| Reverse(task.age));
        let routes: Vec<Vec<usize>> = open
            .iter()
            .map(|task| self.route(task.sender, task.worker))
            .collect();
        for hop in routes.iter().flat_map(|route| route.windows(2)) {
            let ends = [(hop[0], hop[1]), (hop[1], hop[0])];
            let mut links = self.links.iter_mut();
            if let Some(link) = links.find(|link| ends.contains(&link.ends)) {
                link.sender = Some(hop[0]);
            }
        }
    }

    /// Marks that the daemon did not answer for `seconds`. The rest is its last answer, and
    /// nothing in it is live.
    pub fn lose(&mut self, seconds: i32) {
        self.lost = Some(seconds);
        for link in &mut self.links {
            link.sender = None;
        }
    }

    /// The nickname as it is shown, with the key when another peer has the same one.
    pub(crate) fn name(&self, peer: usize) -> String {
        let Peer { nickname, key, .. } = &self.peers[peer];
        if self.is_namesake(peer) {
            format!("<{nickname}>~{key}")
        } else {
            format!("<{nickname}>")
        }
    }

    /// The average percent of the open tasks that the peer sent or works on, of those that
    /// tell it.
    pub(crate) fn progress(&self, peer: usize) -> Option<i32> {
        let tasks = self.tasks.iter();
        let open = tasks.filter(|task| task.state.is_open() && task.is_of(peer));
        let told = open.filter_map(|task| task.percent);
        let percents: Vec<i32> = told.map(|percent| percent.clamp(0, 100)).collect();
        let count = i32::try_from(percents.len()).ok()?;
        percents.iter().sum::<i32>().checked_div(count)
    }

    /// The name of the one that did a line of the log.
    pub(crate) fn actor_name(&self, actor: &Actor) -> String {
        match actor {
            Actor::Peer(peer) => self.name(*peer),
            Actor::Gone(nickname) => format!("<{nickname}>"),
        }
    }

    pub(crate) fn is_namesake(&self, peer: usize) -> bool {
        let nickname = &self.peers[peer].nickname;
        let same = self
            .peers
            .iter()
            .filter(|other| other.nickname == *nickname);
        same.count() > 1
    }

    /// The peers with a direct connection to `peer`.
    pub(crate) fn neighbors(&self, peer: usize) -> Vec<usize> {
        let others = self.links.iter().filter_map(|link| match link.ends {
            (one, two) if one == peer => Some(two),
            (one, two) if two == peer => Some(one),
            _ => None,
        });
        others.collect()
    }

    /// The peers that a message goes through, with both ends. It is empty when no links lead there.
    pub(crate) fn route(&self, from: usize, to: usize) -> Vec<usize> {
        let mut before = vec![None; self.peers.len()];
        let mut queue = VecDeque::from([from]);
        while let Some(at) = queue.pop_front() {
            let mut new = self.neighbors(at);
            new.retain(|next| *next != from && before[*next].is_none());
            for next in &new {
                before[*next] = Some(at);
            }
            queue.extend(new);
        }
        let mut route = vec![to];
        let mut at = to;
        while at != from {
            let Some(previous) = before[at] else {
                return Vec::new();
            };
            route.push(previous);
            at = previous;
        }
        route.reverse();
        route
    }
}

/// The states of the task list of the agent-gossip plugins (`openBadge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    /// The worker did not take it yet.
    Waiting,
    /// The worker is on it.
    Working,
    /// The worker needs an answer from the sender.
    Question,
    /// The sender has a result to review.
    Result,
    /// The worker needs its own user.
    WaitingUser,
    /// The worker does not go on until the sender does something.
    Parked,
    /// The worker did not check in for too long.
    Overdue,
    /// The sender approved the result.
    Done,
    /// The worker could not do it.
    Failed,
    /// The sender called it off.
    Canceled,
}

impl TaskState {
    pub(crate) fn is_open(self) -> bool {
        !matches!(self, Self::Done | Self::Failed | Self::Canceled)
    }

    /// Someone must do something, or the task does not go on.
    pub(crate) fn needs_attention(self) -> bool {
        matches!(
            self,
            Self::Question | Self::Result | Self::WaitingUser | Self::Parked | Self::Overdue
        )
    }
}

/// A piece of work that one peer gave to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// What it is about.
    /// What its sender called it, or what it is by its content.
    pub label: String,
    /// The peer that asks for the work.
    pub sender: usize,
    /// The peer that does it.
    pub worker: usize,
    /// Where it is.
    pub state: TaskState,
    /// How much of the work is done, when the worker tells it.
    pub percent: Option<i32>,
    /// The time from its start to now, or to its end, when the source knows it.
    pub age: Option<i32>,
}

impl Event {
    pub(crate) fn is_about(&self, peer: usize) -> bool {
        self.actor.peer() == Some(peer) || self.other == Some(peer)
    }
}

impl Task {
    /// The peer sent it or does the work.
    pub(crate) fn is_of(&self, peer: usize) -> bool {
        self.sender == peer || self.worker == peer
    }
}

/// The sorts of events, which the log colors apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// A peer came, left or came back.
    Presence,
    /// A message to the gossip.
    Message,
    /// A step of a task.
    Task,
    /// A connection changed.
    Link,
    /// Something that a person looks at.
    Problem,
}

/// Who did what a line of the log tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// A peer of the topology, by index.
    Peer(usize),
    /// One that left the gossip, so that no peer stands for it, by nickname.
    Gone(String),
}

impl Actor {
    pub(crate) fn peer(&self) -> Option<usize> {
        match self {
            Self::Peer(peer) => Some(*peer),
            Self::Gone(_) => None,
        }
    }
}

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The clock time, as it is shown.
    pub time: String,
    /// What sort of event it is.
    pub kind: EventKind,
    /// Who did it.
    pub actor: Actor,
    /// The other end of the task that it is about.
    pub other: Option<usize>,
    /// What it did, in one or two words.
    pub action: &'static str,
    /// The label of the task, the message or the path.
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::{InvalidSnapshot, Link, Path, Peer, Snapshot, Task, TaskState, Topology};

    fn peer(key: &str) -> Peer {
        Peer {
            nickname: "amber-fox".to_owned(),
            key: key.to_owned(),
            is_observer: false,
            pane: None,
            computer: None,
            harness: None,
            model: None,
            reports_tasks: false,
            quiet: None,
            ping: None,
        }
    }

    fn link(one: usize, two: usize) -> Link {
        Link {
            ends: (one, two),
            path: Path::Udp,
            place: None,
            sender: Some(one),
        }
    }

    fn task(worker: usize, percent: Option<i32>) -> Task {
        Task {
            label: "a task".to_owned(),
            sender: 1,
            worker,
            state: TaskState::Working,
            percent,
            age: None,
        }
    }

    #[test]
    fn a_snapshot_whose_parts_do_not_agree_is_refused() {
        let two = vec![peer("a"), peer("b")];
        let cases = [
            (Snapshot::default(), InvalidSnapshot::NoObserver),
            (
                Snapshot {
                    peers: vec![peer("a"), peer("a")],
                    ..Snapshot::default()
                },
                InvalidSnapshot::RepeatedKey("a".to_owned()),
            ),
            (
                Snapshot {
                    peers: two.clone(),
                    links: vec![link(1, 1)],
                    ..Snapshot::default()
                },
                InvalidSnapshot::SelfLink(1),
            ),
            (
                Snapshot {
                    peers: two.clone(),
                    links: vec![link(0, 2)],
                    ..Snapshot::default()
                },
                InvalidSnapshot::UnknownPeer(2),
            ),
            (
                Snapshot {
                    peers: two,
                    tasks: vec![task(7, None)],
                    ..Snapshot::default()
                },
                InvalidSnapshot::UnknownPeer(7),
            ),
        ];
        for (snapshot, expected) in cases {
            assert_eq!(
                Topology::new(snapshot),
                Err(expected),
                "the first fault is told"
            );
        }
    }

    #[test]
    fn a_task_that_tells_no_percent_is_not_in_the_average() {
        let snapshot = Snapshot {
            peers: vec![peer("a"), peer("b"), peer("c")],
            tasks: vec![task(2, Some(40)), task(2, None)],
            ..Snapshot::default()
        };
        let mut topology = Topology::new(snapshot).expect("the parts agree");
        assert_eq!(topology.progress(2), Some(40), "one of the two tells it");
        topology.tasks.remove(0);
        assert_eq!(
            topology.progress(2),
            None,
            "nothing is known, so there is no bar"
        );
    }

    #[test]
    fn a_lost_daemon_leaves_nothing_live() {
        let snapshot = Snapshot {
            peers: vec![peer("a"), peer("b")],
            links: vec![link(0, 1)],
            ..Snapshot::default()
        };
        let mut topology = Topology::new(snapshot).expect("the parts agree");
        topology.lose(3);
        assert_eq!(topology.lost, Some(3), "the screen tells for how long");
        assert_eq!(topology.links[0].sender, None, "no task flows");
    }

    #[test]
    fn a_message_may_go_through_the_observer() {
        let link = |other| Link {
            ends: (0, other),
            path: Path::Udp,
            place: None,
            sender: None,
        };
        let snapshot = Snapshot {
            peers: vec![peer("observer"), peer("one"), peer("two")],
            links: vec![link(1), link(2)],
            ..Snapshot::default()
        };
        let topology = Topology::new(snapshot).expect("each link names a peer of the list");
        assert_eq!(
            topology.route(1, 2),
            [1, 0, 2],
            "it is a hop like any member"
        );
    }
}
