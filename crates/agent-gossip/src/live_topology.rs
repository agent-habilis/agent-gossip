use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::Duration;

use agent_gossip_topology::topology::{Actor, Event, EventKind, Link, Path, Peer, Snapshot};
use serde_json::Value;

/// The lines of the log that are kept: the oldest goes first. More than any screen shows.
const LOG_LINES: usize = 200;

/// The members that are followed, past which the rest are left out. A gossip is far below it.
const MEMBERS: usize = 512;

/// The longest text of a peer that reaches the screen, in characters.
const TEXT_CHARS: usize = 80;

const KEY_CHARS: usize = 8;

/// A new daemon learns its roster over a few seconds. A member that shows up in this time was
/// there before, as far as anyone can tell.
const SETTLE: Duration = Duration::from_secs(10);

/// The daemon that the screen reads from.
pub(crate) struct Viewer {
    /// The name of the gossip it watches.
    pub(crate) gossip: String,
    pub(crate) nickname: String,
    pub(crate) pubkey: String,
}

/// What the daemon answered in one round.
#[derive(Default)]
pub(crate) struct Replies {
    pub(crate) peers: Value,
    pub(crate) topology: Value,
    pub(crate) meta: Value,
    /// The round trips of the last ping, in milliseconds, by nickname. A nickname that two peers
    /// hold has none.
    pub(crate) pings: HashMap<String, u64>,
}

/// The time of one round.
pub(crate) struct Moment {
    /// Since the screen opened.
    pub(crate) elapsed: Duration,
    /// As the log shows it.
    pub(crate) clock: String,
}

struct Member {
    key: String,
    nickname: String,
    quiet: bool,
    /// `None` for a member that was there when the screen opened: nobody knows when it joined.
    arrived: Option<Duration>,
}

impl Member {
    /// Take the row of this round, `None` when the roster has it no more, and give what to log.
    fn follow(&mut self, row: Option<&Value>, clock: &str) -> Option<Line> {
        let (kind, action) = match row.map(is_quiet) {
            None => (EventKind::Presence, "left"),
            Some(quiet) if quiet == self.quiet => return None,
            Some(true) => (EventKind::Problem, "quiet"),
            Some(false) => (EventKind::Presence, "back"),
        };
        self.quiet = action == "quiet";
        Some(Line {
            clock: clock.to_owned(),
            kind,
            subject: self.subject(),
            action,
            detail: String::new(),
        })
    }

    fn subject(&self) -> Subject {
        Subject {
            key: self.key.clone(),
            nickname: self.nickname.clone(),
        }
    }
}

/// Who a line of the log is about. An index would go stale with the next round, and the name is
/// for when the member is gone.
struct Subject {
    key: String,
    nickname: String,
}

struct Line {
    clock: String,
    kind: EventKind,
    subject: Subject,
    action: &'static str,
    detail: String,
}

/// What one round cannot tell: the order of the members, when they came, and the log.
pub(crate) struct LiveTopology {
    viewer: Viewer,
    /// In the order of the screen, so that the graph does not move when one comes.
    members: Vec<Member>,
    log: VecDeque<Line>,
}

impl LiveTopology {
    pub(crate) fn new(viewer: Viewer) -> Self {
        Self {
            viewer,
            members: Vec::new(),
            log: VecDeque::new(),
        }
    }

    pub(crate) fn snapshot(&mut self, replies: &Replies, moment: &Moment) -> Snapshot {
        self.follow(rows(&replies.peers), moment);
        let peers = self.peers(replies, moment);
        let links = self.links(replies);
        let log = self.events();
        Snapshot {
            gossip: clean(&self.viewer.gossip),
            peers,
            links,
            tasks: Vec::new(),
            log,
        }
    }

    /// Note what the events of one read say that no roster shows: who spoke to the gossip.
    pub(crate) fn hear(&mut self, events: &Value) {
        let spoken = items(events).iter().filter(|event| {
            event["type"] == "broadcast" && !event["self"].as_bool().unwrap_or(false)
        });
        for event in spoken {
            let key = event["pubkey"].as_str().unwrap_or_default();
            let subject = Subject {
                key: key.to_owned(),
                nickname: clean(event["author"].as_str().unwrap_or_default()),
            };
            let body = event["body"].as_str().unwrap_or_default();
            self.note(Line {
                clock: clock_of(event["ts"].as_u64().unwrap_or_default()),
                kind: EventKind::Message,
                subject,
                action: "says",
                detail: clean(first_line(body)),
            });
        }
    }

    fn follow(&mut self, rows: &[Value], moment: &Moment) {
        let mut present: HashMap<&str, &Value> = HashMap::new();
        for row in rows {
            if let Some(key) = row["pubkey"].as_str()
                && key != self.viewer.pubkey
            {
                present.insert(key, row);
            }
        }
        let mut lines = Vec::new();
        self.members.retain_mut(|member| {
            let row = present.remove(member.key.as_str());
            lines.extend(member.follow(row, &moment.clock));
            row.is_some()
        });
        let is_settled = moment.elapsed >= SETTLE;
        let mut new: Vec<Member> = present
            .into_iter()
            .map(|(key, row)| Member {
                key: key.to_owned(),
                nickname: clean(row["nickname"].as_str().unwrap_or_default()),
                quiet: is_quiet(row),
                arrived: is_settled.then_some(moment.elapsed),
            })
            .collect();
        new.sort_by(|left, right| (&left.nickname, &left.key).cmp(&(&right.nickname, &right.key)));
        new.truncate(MEMBERS.saturating_sub(self.members.len()));
        if is_settled {
            lines.extend(new.iter().map(|member| Line {
                clock: moment.clock.clone(),
                kind: EventKind::Presence,
                subject: member.subject(),
                action: "joined",
                detail: String::new(),
            }));
        }
        self.members.extend(new);
        for line in lines {
            self.note(line);
        }
    }

    fn note(&mut self, line: Line) {
        if self.log.len() == LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    /// The index of a member on the screen: the viewer is 0, so the members follow from 1.
    fn index_of(&self, key: &str) -> Option<usize> {
        if key == self.viewer.pubkey {
            return Some(0);
        }
        let found = self.members.iter().position(|member| member.key == key);
        found.map(|index| index + 1)
    }

    fn peers(&self, replies: &Replies, moment: &Moment) -> Vec<Peer> {
        let by_key: HashMap<&str, &Value> = rows(&replies.peers)
            .iter()
            .filter_map(|row| Some((row["pubkey"].as_str()?, row)))
            .collect();
        let mut used = HashSet::new();
        let mut short_key = |key: &str| {
            let short: String = key.chars().take(KEY_CHARS).collect();
            // Two keys with one start would make one peer of two, so the second shows its whole key.
            if used.insert(short.clone()) {
                short
            } else {
                clean(key)
            }
        };
        let meta = |key: &str, field: &str| {
            let text = replies.meta["document"][key][field].as_str();
            text.map(clean).filter(|text| !text.is_empty())
        };
        let viewer = &self.viewer;
        let mut peers = vec![Peer {
            nickname: clean(&viewer.nickname),
            key: short_key(&viewer.pubkey),
            harness: None,
            model: None,
            host: None,
            joined: Some(seconds(moment.elapsed)),
            reports_tasks: false,
            quiet: None,
            ping: None,
        }];
        let mut holders: HashMap<&str, usize> = HashMap::new();
        for member in &self.members {
            *holders.entry(member.nickname.as_str()).or_insert(0) += 1;
        }
        peers.extend(self.members.iter().map(|member| {
            let row = by_key.get(member.key.as_str());
            let silence = row.and_then(|row| row["last_seen_secs_ago"].as_u64());
            let silent = capped(silence.unwrap_or_default());
            let is_alone = holders.get(member.nickname.as_str()) == Some(&1);
            let ping = replies.pings.get(&member.nickname);
            let ping = ping.filter(|_| is_alone && !member.quiet);
            let ping = ping.copied().map(capped);
            Peer {
                nickname: member.nickname.clone(),
                key: short_key(&member.key),
                harness: meta(&member.key, "harness"),
                model: meta(&member.key, "model"),
                host: meta(&member.key, "host"),
                joined: member
                    .arrived
                    .map(|arrived| seconds(moment.elapsed.saturating_sub(arrived))),
                reports_tasks: false,
                quiet: member.quiet.then_some(silent),
                ping,
            }
        }));
        peers
    }

    /// The endpoint of an entry of the `topology` reply, with the index of its member.
    fn endpoint_index<'reply>(&self, entry: &'reply Value) -> Option<(&'reply str, usize)> {
        let endpoint = entry["endpoint"].as_str()?;
        let key = entry["pubkey"].as_str()?;
        Some((endpoint, self.index_of(key)?))
    }

    /// The links of the viewer, with their paths, and then those between others, as the
    /// link-state graph tells them.
    fn links(&self, replies: &Replies) -> Vec<Link> {
        let topology = &replies.topology;
        let endpoints = items(&topology["endpoints"]).iter();
        let index_of_endpoint: HashMap<&str, usize> = endpoints
            .filter_map(|entry| self.endpoint_index(entry))
            .collect();
        // A pinned peer is reached through others, whatever path the roster still reads.
        let pinned_links = items(&topology["links"])
            .iter()
            .filter(|link| link["pinned"].as_bool() == Some(true));
        let index_of = |link: &Value| index_of_endpoint.get(link["endpoint"].as_str()?).copied();
        let pinned: HashSet<usize> = pinned_links.filter_map(index_of).collect();
        let own = rows(&replies.peers).iter().filter_map(|row| {
            let index = self.index_of(row["pubkey"].as_str()?)?;
            let path = path_of(row["path"].as_str()?)?;
            let is_direct = index != 0 && !pinned.contains(&index);
            is_direct.then_some(Link {
                ends: (0, index),
                path,
                sender: None,
            })
        });
        let mut links: Vec<Link> = own.collect();
        let others: BTreeSet<(usize, usize)> = items(&topology["topology"]["edges"])
            .iter()
            .filter_map(|edge| {
                let from = *index_of_endpoint.get(edge["from"].as_str()?)?;
                let to = *index_of_endpoint.get(edge["to"].as_str()?)?;
                (from != to && from != 0 && to != 0).then(|| (from.min(to), from.max(to)))
            })
            .collect();
        links.extend(others.into_iter().map(|ends| Link {
            ends,
            path: Path::Unknown,
            sender: None,
        }));
        links
    }

    fn events(&self) -> Vec<Event> {
        let events = self.log.iter().map(|line| {
            let index = self.index_of(&line.subject.key);
            let actor =
                index.map_or_else(|| Actor::Gone(line.subject.nickname.clone()), Actor::Peer);
            Event {
                time: line.clock.clone(),
                kind: line.kind,
                actor,
                other: None,
                action: line.action,
                detail: line.detail.clone(),
            }
        });
        events.collect()
    }
}

/// The time of day of `unix` seconds, in UTC: the log has no date and no time zone.
pub(crate) fn clock_of(unix: u64) -> String {
    let day = unix % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, day / 60 % 60, day % 60)
}

/// A round trip reply as the round trips by nickname. A nickname that answers twice has none.
pub(crate) fn pings_of(reply: &Value) -> HashMap<String, u64> {
    let mut pings = HashMap::new();
    let mut twice = HashSet::new();
    for row in items(&reply["peers"]) {
        let (Some(nickname), Some(millis)) = (row["nickname"].as_str(), row["rtt_ms"].as_u64())
        else {
            continue;
        };
        if pings.insert(clean(nickname), millis).is_some() {
            twice.insert(clean(nickname));
        }
    }
    pings.retain(|nickname, _| !twice.contains(nickname));
    pings
}

/// Text of a peer as the screen may show it: it cannot move the cursor, turn the direction of the
/// line or push the rest away.
fn clean(text: &str) -> String {
    let shown = text.chars().filter(|character| {
        !character.is_control()
            && !matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    shown.take(TEXT_CHARS).collect()
}

fn path_of(label: &str) -> Option<Path> {
    match label {
        "ip" => Some(Path::Ip),
        "webrtc" => Some(Path::Webrtc),
        "relay" => Some(Path::Relay),
        "ip+relay" => Some(Path::IpRelay),
        _ => None,
    }
}

fn seconds(span: Duration) -> i32 {
    capped(span.as_secs())
}

/// The screen counts in `i32`: a number past it stays at its end.
fn capped(number: u64) -> i32 {
    i32::try_from(number).unwrap_or(i32::MAX)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

fn is_quiet(row: &Value) -> bool {
    row["quiet"].as_bool().unwrap_or(false)
}

fn rows(peers: &Value) -> &[Value] {
    items(&peers["peers"])
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use agent_gossip_topology::topology::{Actor, Path, Snapshot, Topology};
    use serde_json::{Value, json};

    use super::{LOG_LINES, LiveTopology, Moment, Replies, Viewer, pings_of};

    const ME: &str = "00000000aaaaaaaa";
    const ALICE: &str = "11111111bbbbbbbb";
    const BOB: &str = "22222222cccccccc";

    fn tracker() -> LiveTopology {
        LiveTopology::new(Viewer {
            gossip: "room".to_owned(),
            nickname: "observer-1".to_owned(),
            pubkey: ME.to_owned(),
        })
    }

    fn row(nickname: &str, key: &str, path: &str) -> Value {
        json!({"nickname": nickname, "pubkey": key, "path": path, "quiet": false,
            "last_seen_secs_ago": 3})
    }

    fn replies(peers: &[Value]) -> Replies {
        Replies {
            peers: json!({"peers": peers}),
            ..Replies::default()
        }
    }

    fn at(seconds: u64) -> Moment {
        Moment {
            elapsed: Duration::from_secs(seconds),
            clock: format!("00:00:{seconds:02}"),
        }
    }

    fn names(snapshot: &Snapshot) -> Vec<&str> {
        let peers = snapshot.peers.iter();
        peers.map(|peer| peer.nickname.as_str()).collect()
    }

    fn lines(snapshot: &Snapshot) -> Vec<(&Actor, &str)> {
        let log = snapshot.log.iter();
        log.map(|event| (&event.actor, event.action)).collect()
    }

    #[test]
    fn the_observer_is_first_and_a_newcomer_goes_last() {
        let mut tracker = tracker();
        let bob = row("bob", BOB, "ip");
        let first = tracker.snapshot(&replies(std::slice::from_ref(&bob)), &at(0));
        assert_eq!(names(&first), ["observer-1", "bob"], "the viewer leads");
        assert_eq!(first.peers[1].joined, None, "nobody saw bob come");
        assert_eq!(
            lines(&first),
            [],
            "who is there at the start did not just join"
        );

        let second = tracker.snapshot(&replies(&[row("alice", ALICE, "ip"), bob]), &at(20));
        assert_eq!(
            names(&second),
            ["observer-1", "bob", "alice"],
            "a sort by name would move bob"
        );
        assert_eq!(second.peers[2].joined, Some(0), "the screen saw alice come");
        assert_eq!(lines(&second), [(&Actor::Peer(2), "joined")], "one came");
        assert!(
            Topology::new(second).is_ok(),
            "the parts of a mapped snapshot agree"
        );
    }

    #[test]
    fn silence_return_and_leaving_go_to_the_log() {
        let mut tracker = tracker();
        let mut alice = row("alice", ALICE, "ip");
        tracker.snapshot(&replies(&[alice.clone()]), &at(0));
        alice["quiet"] = true.into();
        alice["path"] = "unknown".into();
        let quiet = tracker.snapshot(&replies(&[alice.clone()]), &at(1));
        assert_eq!(quiet.peers[1].quiet, Some(3), "the silence of the roster");
        assert_eq!(quiet.links, [], "a quiet peer has no path, so no link");
        alice["quiet"] = false.into();
        tracker.snapshot(&replies(&[alice]), &at(2));
        let gone = tracker.snapshot(&replies(&[]), &at(3));
        let left = Actor::Gone("alice".to_owned());
        assert_eq!(
            lines(&gone),
            [(&left, "quiet"), (&left, "back"), (&left, "left")],
            "no peer stands for one that left"
        );
        assert!(Topology::new(gone).is_ok(), "the log names no missing peer");
    }

    #[test]
    fn links_come_from_own_paths_and_from_the_link_state_graph() {
        let mut replies = replies(&[row("alice", ALICE, "relay"), row("bob", BOB, "ip")]);
        replies.topology = json!({
            "topology": {"edges": [
                {"from": "ea", "to": "eb", "metric": 1},
                {"from": "eb", "to": "ea", "metric": 1},
                {"from": "me", "to": "ea", "metric": 1},
            ]},
            "endpoints": [
                {"pubkey": ALICE, "endpoint": "ea"},
                {"pubkey": BOB, "endpoint": "eb"},
                {"pubkey": ME, "endpoint": "me"},
            ],
            "links": [{"endpoint": "eb", "pinned": true}],
        });
        let snapshot = tracker().snapshot(&replies, &at(0));
        let links: Vec<((usize, usize), Path)> = snapshot
            .links
            .iter()
            .map(|link| (link.ends, link.path))
            .collect();
        assert_eq!(
            links,
            [((0, 1), Path::Relay), ((1, 2), Path::Unknown)],
            "a pinned peer is no direct link, and two directions are one"
        );
    }

    #[test]
    fn what_a_peer_says_about_itself_is_cleaned() {
        let mut replies = replies(&[row("al\u{1b}[2Jice", ALICE, "ip"), row("bob", BOB, "ip")]);
        replies.meta = json!({"document": {ALICE: {
            "model": "m\n1", "harness": "h\u{202e}", "host": "",
        }}});
        replies.pings = pings_of(&json!({"peers": [
            {"nickname": "bob", "rtt_ms": 12}, {"nickname": "al[2Jice", "rtt_ms": 5},
            {"nickname": "al[2Jice", "rtt_ms": 6},
        ]}));
        let snapshot = tracker().snapshot(&replies, &at(0));
        let alice = &snapshot.peers[1];
        assert_eq!(alice.nickname, "al[2Jice", "no escape reaches the terminal");
        assert_eq!(alice.model.as_deref(), Some("m1"), "no new line");
        assert_eq!(alice.harness.as_deref(), Some("h"), "no turn of direction");
        assert_eq!(alice.host, None, "an empty text says nothing");
        assert_eq!(alice.ping, None, "two answers of one name name no peer");
        assert_eq!(snapshot.peers[2].ping, Some(12), "one answer is bob's");
        assert_eq!(snapshot.peers[0].key, "00000000", "the start of the key");
    }

    #[test]
    fn a_broadcast_is_one_short_line_and_the_log_is_bounded() {
        let mut tracker = tracker();
        let peers = replies(&[row("alice", ALICE, "ip")]);
        tracker.snapshot(&peers, &at(0));
        let spoken = json!([
            {"type": "broadcast", "pubkey": ALICE, "author": "alice", "body": "hi\nsecond", "self": false,
                "ts": 86_401},
            {"type": "msg", "pubkey": ALICE, "author": "alice", "body": "private", "self": false},
        ]);
        for _ in 0..LOG_LINES * 2 {
            tracker.hear(&spoken);
        }
        let snapshot = tracker.snapshot(&peers, &at(1));
        assert_eq!(snapshot.log.len(), LOG_LINES, "the oldest lines went");
        assert_eq!(
            snapshot.log[0].detail, "hi",
            "the first line of a broadcast only"
        );
        assert_eq!(snapshot.log[0].actor, Actor::Peer(1), "alice spoke");
        assert_eq!(
            snapshot.log[0].time, "00:00:01",
            "the time of day of its frame"
        );
    }
}
