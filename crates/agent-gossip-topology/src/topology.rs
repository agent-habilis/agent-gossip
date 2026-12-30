use std::collections::VecDeque;

/// How two peers with a direct connection reach each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Path {
    Ip,
    Webrtc,
    Relay,
    /// Both work, and the connection has not settled on one.
    IpRelay,
    Unknown,
}

impl Path {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Webrtc => "webrtc",
            Self::Relay => "relay",
            Self::IpRelay => "ip+relay",
            Self::Unknown => "unknown",
        }
    }
}

/// All spans of time are in seconds.
#[derive(Debug, Clone)]
pub(crate) struct Peer {
    pub nickname: String,
    /// The start of the public key. It tells apart two peers with one nickname.
    pub key: String,
    // A peer publishes these about itself, or it does not.
    pub harness: Option<String>,
    pub model: Option<String>,
    pub host: Option<String>,
    /// The time since it joined.
    pub joined: i32,
    /// The time since the last sign of life, when that is too long ago.
    pub quiet: Option<i32>,
    /// The last round trip from the observer to it, in milliseconds. A quiet peer has none.
    pub ping: Option<i32>,
}

/// A direct connection between two peers, by index.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Link {
    pub ends: (usize, usize),
    pub path: Path,
    /// The end that an open task comes from. The task may go on to a peer behind the other end.
    pub sender: Option<usize>,
}

/// The peer at index 0 is the observer: the node of this dashboard. It is a member that only looks.
/// It has no agent, so it takes no part in a task, and nothing goes through it.
#[derive(Debug, Clone)]
pub(crate) struct Topology {
    pub gossip: String,
    pub peers: Vec<Peer>,
    pub links: Vec<Link>,
    /// The tasks between all peers, the ones to look at first.
    pub tasks: Vec<Task>,
    /// What happened in the gossip, the newest last.
    pub log: Vec<Event>,
    /// The time since the daemon stopped to answer. All else is from before that.
    pub lost: Option<i32>,
}

impl Topology {
    /// The nickname as it is shown, with the key when another peer has the same one.
    pub(crate) fn name(&self, peer: usize) -> String {
        let Peer { nickname, key, .. } = &self.peers[peer];
        if self.is_namesake(peer) {
            format!("<{nickname}>~{key}")
        } else {
            format!("<{nickname}>")
        }
    }

    /// The average percent of the open tasks that the peer sent or works on, if it has one.
    pub(crate) fn progress(&self, peer: usize) -> Option<i32> {
        let tasks = self.tasks.iter();
        let open = tasks.filter(|task| task.state.is_open() && task.is_of(peer));
        let percents: Vec<i32> = open.map(|task| task.percent.clamp(0, 100)).collect();
        let count = i32::try_from(percents.len()).ok()?;
        percents.iter().sum::<i32>().checked_div(count)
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
            if at == 0 && from != 0 {
                continue;
            }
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
pub(crate) enum TaskState {
    /// The worker did not take it yet.
    Waiting,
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
    Done,
    Failed,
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

#[derive(Debug, Clone)]
pub(crate) struct Task {
    pub label: String,
    pub sender: usize,
    pub worker: usize,
    pub state: TaskState,
    pub percent: i32,
    /// The time from its start to now, or to its end.
    pub age: i32,
}

impl Event {
    pub(crate) fn is_about(&self, peer: usize) -> bool {
        self.peer == peer || self.other == Some(peer)
    }
}

impl Task {
    /// The peer sent it or does the work.
    pub(crate) fn is_of(&self, peer: usize) -> bool {
        self.sender == peer || self.worker == peer
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventKind {
    Presence,
    Message,
    Task,
    Link,
    Problem,
}

#[derive(Debug, Clone)]
pub(crate) struct Event {
    pub time: String,
    pub kind: EventKind,
    /// The peer that did it.
    pub peer: usize,
    /// The other end of the task that it is about.
    pub other: Option<usize>,
    /// What it did, in one or two words.
    pub action: &'static str,
    /// The label of the task, the message or the path.
    pub detail: String,
}
