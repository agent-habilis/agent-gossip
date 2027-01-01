use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use agent_gossip_topology::pane::Pane;
use agent_gossip_topology::topology::{
    Actor, Computer, Event, EventKind, Link, Path, Peer, Place, Snapshot, Task, TaskState,
};
use chrono::{TimeZone, Timelike};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::watch;

use crate::a2a::telemetry_report::{PathKind, PathReport, TelemetryReport, path_in_use};
use crate::live_task::{self, LinkClaims, LiveTask, Told};

/// The lines of the log that are kept: the oldest goes first. More than any screen shows.
const LOG_LINES: usize = 200;

/// The tasks of one snapshot: the open ones first, the newest first.
const TASKS_SHOWN: usize = 256;

/// The tasks whose state is remembered, for the log. The one that was last heard of the longest
/// ago goes first.
const TASKS_SEEN: usize = 1024;

/// The task lines of one round that name one member, so that no member and no pair of them can
/// fill the log. The rest are dropped.
const TELLER_LINES: usize = 8;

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
    /// How far the gossip can be found.
    pub(crate) visibility: Option<Place>,
    /// The kind of this computer, which the screen and its daemon run on, once it is read.
    pub(crate) computer: watch::Receiver<Option<Computer>>,
    pub(crate) nickname: String,
    pub(crate) pubkey: String,
    /// The time of day of `unix` seconds, as the log shows it.
    pub(crate) clock: fn(u64) -> String,
    /// The host of this screen, when the screen runs in rex and so can show a pane of this host.
    pub(crate) rex_host: Option<String>,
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
    /// What each peer that answered tells about itself, by its key.
    pub(crate) telemetry: HashMap<String, TelemetryReport>,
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
    /// It only watches the gossip.
    is_observer: bool,
}

impl Member {
    /// Take the row of this round, `None` when the roster has it no more, and give what to log.
    fn follow(&mut self, row: Option<&Value>, clock: &str) -> Option<Line> {
        // The role can arrive after the row.
        self.is_observer |= row.is_some_and(is_observer);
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
            other: None,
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
    /// The other end of a task or a link.
    other: Option<Subject>,
    action: &'static str,
    detail: String,
}

/// What the log knows of a task.
struct Seen {
    state: TaskState,
    /// Whether it ended, and whether the worker told it: a weaker answer does not take back what
    /// a stronger one said, so a worker that misses a round makes no line.
    weight: (bool, bool),
    /// When it started, in seconds since the screen opened.
    started: i64,
    heard: Duration,
    /// The nicknames of the sender and the worker, for the log of a task whose party left.
    names: (String, String),
}

/// What one round cannot tell: the order of the members, when they came, and the log.
pub(crate) struct LiveTopology {
    viewer: Viewer,
    /// In the order of the screen, so that the graph does not move when one comes.
    members: Vec<Member>,
    log: VecDeque<Line>,
    tasks_seen: HashMap<LiveTask, Seen>,
    /// The task and path lines of this round per member that they name. It is cleared each round,
    /// so the roster bounds it.
    lines_of: HashMap<String, usize>,
    /// The path of each link of the last round, and who told it. A link is between two members,
    /// so `MEMBERS` bounds it.
    paths_seen: HashMap<(String, String), (String, Path, Option<Place>)>,
}

impl LiveTopology {
    pub(crate) fn new(viewer: Viewer) -> Self {
        Self {
            viewer,
            members: Vec::new(),
            log: VecDeque::new(),
            tasks_seen: HashMap::new(),
            lines_of: HashMap::new(),
            paths_seen: HashMap::new(),
        }
    }

    pub(crate) fn snapshot(&mut self, replies: &Replies, moment: &Moment) -> Snapshot {
        self.lines_of.clear();
        self.follow(rows(&replies.peers), moment);
        let peers = self.peers(replies);
        let tasks = self.tasks(replies, moment);
        let links = self.links(replies, moment);
        let log = self.events();
        Snapshot {
            gossip: clean(&self.viewer.gossip),
            visibility: self.viewer.visibility,
            peers,
            links,
            tasks,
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
                clock: (self.viewer.clock)(event["ts"].as_u64().unwrap_or_default()),
                kind: EventKind::Message,
                subject,
                other: None,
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
                is_observer: is_observer(row),
            })
            .collect();
        new.sort_by(|left, right| (&left.nickname, &left.key).cmp(&(&right.nickname, &right.key)));
        new.truncate(MEMBERS.saturating_sub(self.members.len()));
        if is_settled {
            lines.extend(new.iter().map(|member| Line {
                clock: moment.clock.clone(),
                kind: EventKind::Presence,
                subject: member.subject(),
                other: None,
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

    fn peers(&self, replies: &Replies) -> Vec<Peer> {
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
        // Any member can write any `rex_block`, so a pane that 2 of them name is offered for none.
        // Members only: the entry of an agent that left may still name the pane of its successor.
        let named = |key: &str| {
            let block = replies.meta["document"][key]["rex_block"].as_str()?;
            Pane::parse(block)
        };
        let mut claims: HashMap<Pane, usize> = HashMap::new();
        for pane in self.members.iter().filter_map(|member| named(&member.key)) {
            *claims.entry(pane).or_insert(0) += 1;
        }
        let pane_of = |key: &str| {
            let host = self.viewer.rex_host.as_deref()?;
            let entry = &replies.meta["document"][key];
            // The text as it came: a cleaned one could name a pane that the peer did not.
            let block = entry["rex_block"].as_str()?;
            let pane = Pane::parse(block).filter(|pane| claims.get(pane) == Some(&1));
            (entry["host"].as_str()? == host).then_some(pane)?
        };
        let links = items(&replies.topology["links"]).iter();
        let round_trip = |link| {
            let link: &Value = link;
            Some((link["key"].as_str()?, link["rtt_ms"].as_u64()?))
        };
        let measured: HashMap<&str, u64> = links.filter_map(round_trip).collect();
        let viewer = &self.viewer;
        let mut peers = vec![Peer {
            nickname: clean(&viewer.nickname),
            key: short_key(&viewer.pubkey),
            is_observer: true,
            harness: None,
            model: None,
            pane: None,
            computer: *viewer.computer.borrow(),
            reports_tasks: true,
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
            // The open connection measures the round trip itself; a ping tells it of the rest.
            let pinged = replies.pings.get(&member.nickname).filter(|_| is_alone);
            let millis = measured.get(member.key.as_str()).or(pinged);
            let ping = millis.filter(|_| !member.quiet).copied().map(capped);
            let quiet = member.quiet.then_some(silent);
            let reports_tasks = replies.telemetry.contains_key(&member.key);
            Peer {
                nickname: member.nickname.clone(),
                key: short_key(&member.key),
                is_observer: member.is_observer,
                harness: meta(&member.key, "harness"),
                model: meta(&member.key, "model"),
                pane: pane_of(&member.key),
                computer: replies
                    .telemetry
                    .get(&member.key)
                    .and_then(|report| report.computer),
                reports_tasks,
                quiet,
                ping,
            }
        }));
        peers
    }

    /// The tasks between members: the screen's own node has no agent, so it is a party to none.
    fn tasks(&mut self, replies: &Replies, moment: &Moment) -> Vec<Task> {
        let mut rows = Vec::new();
        for (key, told) in live_task::merged(&replies.telemetry) {
            let claim = told.claim;
            if !claim.is_ended() && self.has_seen_end(&key, moment) {
                continue;
            }
            let state = live_task::shown_state(claim);
            let label = clean(told.label);
            let report = claim.row();
            let news = Told {
                claim,
                label: label.as_str(),
                teller: told.teller,
            };
            let member = |of: &str| self.agent_index(of);
            let (Some(sender), Some(worker)) = (member(&key.sender), member(&key.worker)) else {
                self.log_departed(&key, &news, moment);
                continue;
            };
            let started = if self.is_denied(&key, told.teller, replies) {
                let age = claim.row().age_secs;
                let elapsed = moment.elapsed.as_secs().cast_signed();
                elapsed.saturating_sub_unsigned(age)
            } else {
                self.log_task(&key, &news, moment)
            };
            let place = (claim.is_ended(), Reverse(started), key.digest);
            let task = Task {
                label,
                sender,
                worker,
                state,
                percent: report.percent.map(|percent| i32::from(percent.min(100))),
                age: Some(capped(report.age_secs)),
            };
            rows.push((place, task));
        }
        self.forget_tasks();
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        rows.truncate(TASKS_SHOWN);
        rows.into_iter().map(|(_, task)| task).collect()
    }

    /// The index of a member that can be a party to a task: an observer runs no agent.
    fn agent_index(&self, key: &str) -> Option<usize> {
        let index = self.index_of(key).filter(|index| *index != 0)?;
        let member = self.members.get(index - 1)?;
        (!member.is_observer).then_some(index)
    }

    /// A task with a party that left has no card for a row, and the log still tells how it ended.
    fn log_departed(&mut self, key: &LiveTask, task: &Told<'_>, moment: &Moment) {
        if task.claim.is_ended() && self.tasks_seen.contains_key(key) {
            self.log_task(key, task, moment);
        }
    }

    /// Follow one task, log what is new about it, and give when it started.
    fn log_task(&mut self, key: &LiveTask, task: &Told<'_>, moment: &Moment) -> i64 {
        let (started, line) = self.follow_task(key, task, moment);
        if let Some(line) = line
            && self.has_room([&key.sender, &key.worker])
        {
            self.note(line);
        }
        started
    }

    /// Count a line against the 2 members that it names, and say whether both have room for it.
    /// Who told it says nothing: 2 members can tell the same invented tasks of each other.
    fn has_room(&mut self, parties: [&String; 2]) -> bool {
        let lines = |of: &String| self.lines_of.get(of).copied().unwrap_or_default();
        if parties.iter().any(|of| lines(of) >= TELLER_LINES) {
            return false;
        }
        for of in parties {
            *self.lines_of.entry(of.clone()).or_insert(0) += 1;
        }
        true
    }

    /// Whether 1 member alone tells of a task that the screen has not followed, and the other party
    /// answered with all its tasks and knows of none. The row shows what the member says, and the log waits for both.
    fn is_denied(&self, key: &LiveTask, teller: Option<&str>, replies: &Replies) -> bool {
        teller.is_some_and(|teller| {
            let other = if teller == key.sender {
                &key.worker
            } else {
                &key.sender
            };
            let has_all = replies
                .telemetry
                .get(other)
                .is_some_and(|report| !report.cut);
            has_all && !self.tasks_seen.contains_key(key)
        })
    }

    /// Whether the task ended in front of this screen. A party forgets an end after a while, and
    /// the other one may never have taken it, so its open claim is all that is left.
    fn has_seen_end(&mut self, key: &LiveTask, moment: &Moment) -> bool {
        let seen = self.tasks_seen.get_mut(key).filter(|seen| seen.weight.0);
        seen.map(|seen| seen.heard = moment.elapsed).is_some()
    }

    /// When one task started, and what is new about it for the log.
    fn follow_task(
        &mut self,
        key: &LiveTask,
        task: &Told<'_>,
        moment: &Moment,
    ) -> (i64, Option<Line>) {
        let claim = task.claim;
        let state = live_task::shown_state(claim);
        let weight = (claim.is_ended(), claim.is_by_worker());
        let elapsed = moment.elapsed.as_secs();
        let age = claim.row().age_secs;
        let detail = task.label;
        let (sender, worker) = self.parties(key);
        let line = |actor: &str, other: &str, kind, action| {
            let subject = |of: &str| Subject {
                key: of.to_owned(),
                nickname: if of == key.sender { &sender } else { &worker }.clone(),
            };
            Line {
                clock: moment.clock.clone(),
                kind,
                subject: subject(actor),
                other: Some(subject(other)),
                action,
                detail: detail.to_owned(),
            }
        };
        let (started, news) = match self.tasks_seen.get(key) {
            None => {
                let started = elapsed.cast_signed().saturating_sub_unsigned(age);
                // One that is older than the screen was not sent in front of it.
                let news = (age <= elapsed)
                    .then(|| line(&key.sender, &key.worker, EventKind::Task, "sent"));
                (started, news)
            }
            Some(seen) if weight < seen.weight => return (seen.started, None),
            // A task has 1 end in the log: a cancel that crosses a completion says no more.
            Some(seen) if seen.state == state || seen.weight.0 => (seen.started, None),
            Some(seen) => {
                let (kind, action) = step_to(state, seen.state);
                // The sender cancels, and when it left the line names the party that stays.
                let is_sender =
                    state == TaskState::Canceled && self.index_of(&key.sender).is_some();
                let (actor, other) = if is_sender {
                    (&key.sender, &key.worker)
                } else {
                    (&key.worker, &key.sender)
                };
                (seen.started, Some(line(actor, other, kind, action)))
            }
        };
        let seen = Seen {
            state,
            weight,
            started,
            heard: moment.elapsed,
            names: (sender, worker),
        };
        self.tasks_seen.insert(key.clone(), seen);
        (started, news)
    }

    fn forget_tasks(&mut self) {
        let Some(over) = self.tasks_seen.len().checked_sub(TASKS_SEEN) else {
            return;
        };
        let mut oldest: Vec<(Duration, LiveTask)> = self
            .tasks_seen
            .iter()
            .map(|(key, seen)| (seen.heard, key.clone()))
            .collect();
        oldest.sort();
        for (_, key) in oldest.into_iter().take(over) {
            self.tasks_seen.remove(&key);
        }
    }

    /// The nicknames of the sender and the worker of a task. One that left keeps the one that it
    /// had.
    fn parties(&self, key: &LiveTask) -> (String, String) {
        let seen = self.tasks_seen.get(key).map(|seen| seen.names.clone());
        let (sender, worker) = seen.unwrap_or_default();
        let name = |of: &str, kept: String| {
            let member = self.members.iter().find(|member| member.key == of);
            member.map_or(kept, |member| member.nickname.clone())
        };
        (name(&key.sender, sender), name(&key.worker, worker))
    }

    fn subject_of(&self, key: &str) -> Subject {
        let member = self.members.iter().find(|member| member.key == key);
        member.map_or_else(
            || Subject {
                key: key.to_owned(),
                nickname: String::new(),
            },
            Member::subject,
        )
    }

    /// The endpoint of an entry of the `topology` reply, with the index of its member.
    fn endpoint_index<'reply>(&self, entry: &'reply Value) -> Option<(&'reply str, usize)> {
        let endpoint = entry["endpoint"].as_str()?;
        let key = entry["pubkey"].as_str()?;
        Some((endpoint, self.index_of(key)?))
    }

    /// The links with the paths that an end told. A link whose round has no reading keeps the
    /// last one while it is still there.
    fn links(&mut self, replies: &Replies, moment: &Moment) -> Vec<Link> {
        let topology = &replies.topology;
        let endpoints = items(&topology["endpoints"]).iter();
        let index_of_endpoint: HashMap<&str, usize> = endpoints
            .filter_map(|entry| self.endpoint_index(entry))
            .collect();
        let undrawn = self.undrawn(topology);
        let (claims, places) = self.link_claims(replies);
        let graph: HashSet<(usize, usize)> = items(&topology["topology"]["edges"])
            .iter()
            .filter_map(|edge| {
                let from = *index_of_endpoint.get(edge["from"].as_str()?)?;
                let to = *index_of_endpoint.get(edge["to"].as_str()?)?;
                Some((from.min(to), from.max(to)))
            })
            .collect();
        let mut paths = HashMap::new();
        let mut changes = Vec::new();
        let mut links = Vec::new();
        for (ends, teller, path) in claims.told() {
            let (Some(one), Some(two)) = (self.index_of(&ends.0), self.index_of(&ends.1)) else {
                continue;
            };
            let before = self.paths_seen.get(ends);
            let has_moved =
                before.is_some_and(|(told_by, seen, _)| told_by == teller && *seen != path);
            if has_moved && self.has_room([&ends.0, &ends.1]) {
                changes.push(Line {
                    clock: moment.clock.clone(),
                    kind: EventKind::Link,
                    subject: self.subject_of(&ends.0),
                    other: Some(self.subject_of(&ends.1)),
                    action: "path",
                    detail: path_name(path).to_owned(),
                });
            }
            let place = places.get(&(ends.clone(), path)).copied();
            paths.insert(ends.clone(), (teller.to_owned(), path, place));
            links.push(Link {
                ends: (one.min(two), one.max(two)),
                path,
                place,
                sender: None,
            });
        }
        for (ends, seen) in &self.paths_seen {
            if paths.contains_key(ends) {
                continue;
            }
            let (Some(one), Some(two)) = (self.index_of(&ends.0), self.index_of(&ends.1)) else {
                continue;
            };
            let indices = (one.min(two), one.max(two));
            // The viewer is the peer 0, and it reads its own links itself.
            let is_direct = !(indices.0 == 0 && undrawn.contains(&indices.1))
                && [one, two].iter().all(|end| !self.is_quiet_at(*end));
            // An end that did not answer may hold the connection still.
            let is_silent = [&ends.0, &ends.1]
                .into_iter()
                .any(|end| *end != self.viewer.pubkey && !replies.telemetry.contains_key(end));
            if is_direct && (is_silent || graph.contains(&indices)) {
                paths.insert(ends.clone(), seen.clone());
                links.push(Link {
                    ends: indices,
                    path: seen.1,
                    place: seen.2,
                    sender: None,
                });
            }
        }
        links.sort_by_key(|link| link.ends);
        self.paths_seen = paths;
        for change in changes {
            self.note(change);
        }
        links
    }

    /// Whether the member at `index` of the screen is quiet. The viewer never is.
    fn is_quiet_at(&self, index: usize) -> bool {
        let member = index.checked_sub(1).and_then(|at| self.members.get(at));
        member.is_some_and(|member| member.quiet)
    }

    /// The peers, by their place on the screen, whose connection to the viewer gives no line, so
    /// that the line of an earlier round does not stay.
    fn undrawn(&self, topology: &Value) -> HashSet<usize> {
        let links = items(&topology["links"]).iter();
        let undrawn = links.filter(|link| match own_link(link) {
            OwnLink::ThroughOthers | OwnLink::Unread => true,
            OwnLink::Used(_) | OwnLink::Closed => false,
        });
        let index_of = |link: &Value| self.index_of(link["key"].as_str()?);
        undrawn.filter_map(index_of).collect()
    }

    /// The path of each link, and the places that its 2 ends tell.
    fn link_claims(&self, replies: &Replies) -> (LinkClaims<Path>, LinkPlaces) {
        let viewer = self.viewer.pubkey.as_str();
        let mut claims = LinkClaims::new();
        let mut places = LinkPlaces::new();
        for link in items(&replies.topology["links"]) {
            let Some(key) = link["key"].as_str() else {
                continue;
            };
            let is_quiet = self
                .index_of(key)
                .is_none_or(|index| self.is_quiet_at(index));
            if let OwnLink::Used(used) = own_link(link)
                && !is_quiet
            {
                claims.hear(viewer, key, path_of(used.path));
                hear_place(&mut places, (viewer, key), used);
            }
        }
        let told = replies
            .telemetry
            .iter()
            .flat_map(|(teller, report)| report.links.iter().map(move |link| (teller, link)));
        for (teller, link) in told {
            let other = link.peer.to_string();
            claims.hear(teller, &other, path_of(link.used.path));
            hear_place(&mut places, (teller, &other), link.used);
        }
        (claims, places)
    }

    fn events(&self) -> Vec<Event> {
        let events = self.log.iter().map(|line| self.event(line));
        events.collect()
    }

    fn event(&self, line: &Line) -> Event {
        let index = self.index_of(&line.subject.key);
        let actor = index.map_or_else(|| Actor::Gone(line.subject.nickname.clone()), Actor::Peer);
        let other = line.other.as_ref();
        let other = other.and_then(|other| self.index_of(&other.key));
        let detail = line.detail.clone();
        Event {
            time: line.clock.clone(),
            kind: line.kind,
            actor,
            other,
            action: line.action,
            detail,
        }
    }
}

/// The words of the log for a task that went from `before` to `state`.
fn step_to(state: TaskState, before: TaskState) -> (EventKind, &'static str) {
    match state {
        TaskState::Waiting => (EventKind::Task, "waits"),
        TaskState::Working if before == TaskState::Waiting => (EventKind::Task, "started"),
        TaskState::Working => (EventKind::Task, "goes on"),
        TaskState::Question => (EventKind::Problem, "asks"),
        TaskState::Result => (EventKind::Problem, "result"),
        TaskState::WaitingUser => (EventKind::Problem, "asks user"),
        TaskState::Parked => (EventKind::Problem, "parked"),
        TaskState::Overdue => (EventKind::Problem, "overdue"),
        TaskState::Done => (EventKind::Task, "done"),
        TaskState::Failed => (EventKind::Problem, "failed"),
        TaskState::Canceled => (EventKind::Task, "canceled"),
    }
}

fn path_name(path: Path) -> &'static str {
    match path {
        Path::Udp => "udp",
        Path::Webrtc => "webrtc",
        Path::Multihop => "multihop",
        Path::Relay => "relay",
    }
}

/// The place that the ends of a link tell for a path that they use. It lives for one round, and
/// the links of the replies bound it.
type LinkPlaces = HashMap<((String, String), Path), Place>;

/// Where the 2 ends tell different places, the nearer one holds: an end that knows the subnet of
/// the other knows more than one that does not.
fn hear_place(places: &mut LinkPlaces, (one, two): (&str, &str), used: PathReport) {
    let Some(place) = used.place else {
        return;
    };
    let ends = (one.min(two).to_owned(), one.max(two).to_owned());
    let heard = places.entry((ends, path_of(used.path))).or_insert(place);
    *heard = place.min(*heard);
}

/// What the engine says of a connection of the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnLink {
    /// A direct link, with the path that its data takes.
    Used(PathReport),
    /// No open path but the one through other members.
    ThroughOthers,
    /// The path in use is a word that this build does not know.
    Unread,
    /// No path is open.
    Closed,
}

fn own_link(link: &Value) -> OwnLink {
    let open = items(&link["paths"]);
    if open.is_empty() {
        return OwnLink::Closed;
    }
    if open.iter().all(|path| path["path"] == "multihop") {
        return OwnLink::ThroughOthers;
    }
    let open: Vec<PathReport> = open
        .iter()
        .filter_map(|path| PathReport::deserialize(path).ok())
        .collect();
    let used = path_in_use(PathKind::deserialize(&link["path"]).ok(), &open);
    used.map_or(OwnLink::Unread, OwnLink::Used)
}

fn path_of(kind: PathKind) -> Path {
    match kind {
        PathKind::Udp => Path::Udp,
        PathKind::Webrtc => Path::Webrtc,
        PathKind::Multihop => Path::Multihop,
        PathKind::Relay => Path::Relay,
    }
}

/// The time of day of `unix` seconds in `zone`, with the offset that the zone had at that time,
/// so that a clock change does not shift the lines from before it. The log has no date.
pub(crate) fn clock_of<Zone: TimeZone>(unix: u64, zone: &Zone) -> String {
    let at = i64::try_from(unix)
        .ok()
        .and_then(|seconds| zone.timestamp_opt(seconds, 0).single());
    at.map_or_else(String::new, |at| {
        let time = at.naive_local().time();
        format!(
            "{:02}:{:02}:{:02}",
            time.hour(),
            time.minute(),
            time.second()
        )
    })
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

/// The screen counts in `i32`: a number past it stays at its end.
fn capped(number: u64) -> i32 {
    i32::try_from(number).unwrap_or(i32::MAX)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

fn is_observer(row: &Value) -> bool {
    row["role"] == "observer"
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

    use agent_gossip_topology::topology::{Actor, Path, Place, Snapshot, TaskState, Topology};
    use chrono::FixedOffset;
    use serde_json::{Value, json};
    use tokio::sync::watch;

    use super::{
        LOG_LINES, LiveTopology, Moment, OwnLink, Replies, TASKS_SEEN, TASKS_SHOWN, TELLER_LINES,
        Viewer, clock_of, pings_of,
    };
    use crate::a2a::telemetry_report::TelemetryReport;

    const ME: &str = "00000000aaaaaaaa";
    const ALICE: &str = "11111111bbbbbbbb";
    const BOB: &str = "22222222cccccccc";

    /// A fixed offset, so that no test reads the time zone of the machine.
    fn in_india(unix: u64) -> String {
        let zone = FixedOffset::east_opt(5 * 3600 + 30 * 60).expect("less than a day");
        clock_of(unix, &zone)
    }

    fn tracker() -> LiveTopology {
        LiveTopology::new(Viewer {
            gossip: "room".to_owned(),
            visibility: None,
            computer: watch::channel(None).1,
            nickname: "observer-1".to_owned(),
            pubkey: ME.to_owned(),
            clock: in_india,
            rex_host: Some("studio".to_owned()),
        })
    }

    fn row(nickname: &str, key: &str, path: &str) -> Value {
        json!({"nickname": nickname, "pubkey": key, "path": path, "quiet": false,
            "last_seen_secs_ago": 3})
    }

    /// The link of the engine that stands for the `path` of a roster row.
    fn open_link(row: &Value) -> Value {
        let split =
            |path: &str| -> Value { path.split('+').map(|kind| json!({"path": kind})).collect() };
        let paths = row["path"].as_str().map(split);
        let used = row["path"].as_str().and_then(|path| path.split('+').next());
        json!({"key": row["pubkey"], "path": used, "paths": paths})
    }

    fn replies(peers: &[Value]) -> Replies {
        let links: Value = peers.iter().map(open_link).collect();
        Replies {
            peers: json!({"peers": peers}),
            topology: json!({"links": links}),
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
        let bob = row("bob", BOB, "udp");
        let first = tracker.snapshot(&replies(std::slice::from_ref(&bob)), &at(0));
        assert_eq!(names(&first), ["observer-1", "bob"], "the viewer leads");
        assert_eq!(
            lines(&first),
            [],
            "who is there at the start did not just join"
        );

        let second = tracker.snapshot(&replies(&[row("alice", ALICE, "udp"), bob]), &at(20));
        assert_eq!(
            names(&second),
            ["observer-1", "bob", "alice"],
            "a sort by name would move bob"
        );
        assert_eq!(lines(&second), [(&Actor::Peer(2), "joined")], "one came");
        assert!(
            Topology::new(second).is_ok(),
            "the parts of a mapped snapshot agree"
        );
    }

    #[test]
    fn silence_return_and_leaving_go_to_the_log() {
        let mut tracker = tracker();
        let mut alice = row("alice", ALICE, "udp");
        tracker.snapshot(&replies(&[alice.clone()]), &at(0));
        alice["quiet"] = true.into();
        alice["path"] = Value::Null;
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
    fn an_edge_of_the_link_state_graph_is_no_link() {
        let mut replies = replies(&[row("alice", ALICE, "relay"), row("bob", BOB, "udp")]);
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
            "links": [
                {"key": ALICE, "endpoint": "ea", "path": "relay", "paths": [{"path": "relay"}]},
                {"endpoint": "eb", "pinned": true},
            ],
        });
        let snapshot = tracker().snapshot(&replies, &at(0));
        let links: Vec<((usize, usize), Path)> = snapshot
            .links
            .iter()
            .map(|link| (link.ends, link.path))
            .collect();
        assert_eq!(
            links,
            [((0, 1), Path::Relay)],
            "no end told the path of alice and bob, and an edge alone is no link"
        );
    }

    #[test]
    fn a_link_keeps_its_last_path_while_it_is_still_there() {
        let mut tracker = tracker();
        // A report names a peer by a whole key.
        let (alice, bob) = ("aa".repeat(32), "bb".repeat(32));
        let (alice, bob) = (alice.as_str(), bob.as_str());
        let rows = [row("alice", alice, "udp"), row("bob", bob, "udp")];
        let report = |peer: Option<&str>| -> TelemetryReport {
            let links: Vec<Value> = peer
                .into_iter()
                .map(|peer| json!({"peer": peer, "path": "relay"}))
                .collect();
            serde_json::from_value(json!({"tasks": [], "cut": false, "links": links}))
                .expect("a report")
        };
        let round = |live: &mut LiveTopology, told: &[(&str, Option<&str>)], edges: Value| {
            let mut replies = replies(&rows);
            replies.topology = json!({
                "topology": {"edges": edges},
                "endpoints": [
                    {"pubkey": alice, "endpoint": "ea"},
                    {"pubkey": bob, "endpoint": "eb"},
                ],
            });
            replies.telemetry = told
                .iter()
                .map(|(teller, peer)| ((*teller).to_owned(), report(*peer)))
                .collect();
            let snapshot = live.snapshot(&replies, &at(0));
            let mut links = snapshot.links.iter();
            links.find(|link| link.ends == (1, 2)).map(|link| link.path)
        };
        let both = [(alice, None), (bob, None)];
        let edges = json!([{"from": "ea", "to": "eb", "metric": 1}]);
        assert_eq!(
            round(&mut tracker, &both, edges.clone()),
            None,
            "never read"
        );
        let told = [(alice, Some(bob)), (bob, None)];
        assert_eq!(
            round(&mut tracker, &told, json!([])),
            Some(Path::Relay),
            "one end is enough"
        );
        assert_eq!(
            round(&mut tracker, &both, edges),
            Some(Path::Relay),
            "the graph still has it"
        );
        assert_eq!(
            round(&mut tracker, &[(alice, None)], json!([])),
            Some(Path::Relay),
            "bob did not answer"
        );
        assert_eq!(
            round(&mut tracker, &both, json!([])),
            None,
            "both ends say that it is gone"
        );
    }

    /// The path and the place of the link between alice and bob, when alice tells `alices` and bob
    /// tells `bobs`. The path is the one of alice, whose key is the lower.
    fn link_of_two(
        tracker: &mut LiveTopology,
        alices: &Value,
        bobs: &Value,
    ) -> Option<(Path, Option<Place>)> {
        // A link of a report names a whole key.
        let (alice, bob) = ("1".repeat(64), "2".repeat(64));
        let mut replies = replies(&[row("alice", &alice, "udp"), row("bob", &bob, "udp")]);
        let report = |other: &str, used: &Value| -> TelemetryReport {
            let mut link = used.clone();
            link["peer"] = other.into();
            serde_json::from_value(json!({"tasks": [], "cut": false, "links": [link]}))
                .expect("a report of this shape is what a daemon sends")
        };
        replies.telemetry = [
            (alice.clone(), report(&bob, alices)),
            (bob.clone(), report(&alice, bobs)),
        ]
        .into();
        let snapshot = tracker.snapshot(&replies, &at(0));
        let between = snapshot.links.iter().find(|link| link.ends == (1, 2));
        between.map(|link| (link.path, link.place))
    }

    /// The link of the viewer as the engine tells it: the path in use, with each open one.
    fn own_link(used: Option<&str>, open: &Value) -> Option<(Path, Option<Place>)> {
        let mut replies = replies(&[row("alice", ALICE, "udp")]);
        replies.topology = json!({"links": [{"key": ALICE, "path": used, "paths": open}]});
        let snapshot = tracker().snapshot(&replies, &at(0));
        let mut links = snapshot.links.iter();
        links.next().map(|link| (link.path, link.place))
    }

    #[test]
    fn a_link_shows_the_path_in_use_and_its_place() {
        let udp = json!({"path": "udp", "place": "local"});
        let webrtc = json!({"path": "webrtc", "place": "network"});
        let relay = json!({"path": "relay", "place": "internet"});
        let multihop = json!({"path": "multihop"});
        let all = json!([udp, webrtc, multihop, relay]);
        let cases = [
            ("udp", Path::Udp, Some(Place::Local)),
            ("webrtc", Path::Webrtc, Some(Place::Network)),
            ("multihop", Path::Multihop, None),
            ("relay", Path::Relay, Some(Place::Internet)),
        ];
        for (used, path, place) in cases {
            let link = own_link(Some(used), &all);
            assert_eq!(
                link,
                Some((path, place)),
                "{used} is in use, the rest is open"
            );
        }
        assert_eq!(
            own_link(Some("multihop"), &json!([multihop])),
            None,
            "a path through others alone is no direct link"
        );
        assert_eq!(own_link(None, &all), None, "the engine holds no connection");
    }

    #[test]
    fn of_the_places_that_the_two_ends_tell_the_nearer_one_holds() {
        let at_place = |place: Option<&str>| json!({"path": "udp", "place": place});
        let cases = [
            (Some("internet"), Some("network"), Some(Place::Network)),
            (Some("network"), Some("internet"), Some(Place::Network)),
            (Some("network"), Some("local"), Some(Place::Local)),
            (Some("local"), Some("internet"), Some(Place::Local)),
            (None, Some("internet"), Some(Place::Internet)),
            (Some("internet"), None, Some(Place::Internet)),
            (Some("the moon"), Some("network"), Some(Place::Network)),
            (None, None, None),
        ];
        for (alices, bobs, wanted) in cases {
            let link = link_of_two(&mut tracker(), &at_place(alices), &at_place(bobs));
            assert_eq!(
                link,
                Some((Path::Udp, wanted)),
                "alice sees {alices:?}, bob {bobs:?}"
            );
        }
    }

    #[test]
    fn the_place_of_another_path_of_one_end_is_not_the_one_shown() {
        let alices = json!({"path": "relay", "place": "internet"});
        let bobs = json!({"path": "udp", "place": "local"});
        assert_eq!(
            link_of_two(&mut tracker(), &alices, &bobs),
            Some((Path::Relay, Some(Place::Internet))),
            "the line names the path of alice, and its place"
        );
    }

    #[test]
    fn the_place_follows_what_the_ends_tell_now() {
        let mut tracker = tracker();
        let at_place = |place: &str| json!({"path": "udp", "place": place});
        for (told, wanted) in [("internet", Place::Internet), ("network", Place::Network)] {
            let link = link_of_two(&mut tracker, &at_place(told), &at_place(told));
            assert_eq!(
                link,
                Some((Path::Udp, Some(wanted))),
                "{told} takes over from what an earlier round read"
            );
        }
    }

    #[test]
    fn the_log_has_a_line_for_the_path_in_use_and_none_for_a_backup() {
        let mut tracker = tracker();
        let mut round = |used: &str, open: &[&str]| {
            let open: Vec<Value> = open.iter().map(|path| json!({"path": path})).collect();
            let mut replies = replies(&[row("alice", ALICE, "udp")]);
            replies.topology = json!({"links": [{"key": ALICE, "path": used, "paths": open}]});
            let snapshot = tracker.snapshot(&replies, &at(0));
            let told = snapshot.log.iter().filter(|event| event.action == "path");
            let lines: Vec<String> = told.map(|event| event.detail.clone()).collect();
            lines
        };
        let no_line: [String; 0] = [];
        assert_eq!(round("udp", &["udp"]), no_line, "the link is new");
        assert_eq!(round("udp", &["udp", "relay"]), no_line, "a backup opens");
        assert_eq!(round("udp", &["udp"]), no_line, "and closes");
        assert_eq!(
            round("relay", &["udp", "relay"]),
            ["relay"],
            "only a change of where the data goes is news"
        );
    }

    #[test]
    fn the_links_of_the_screen_are_the_open_paths_and_the_round_trip_of_the_engine() {
        let mut replies = replies(&[row("alice", ALICE, "udp"), row("bob", BOB, "udp")]);
        replies.topology = json!({"links": [
            {"key": ALICE, "path": "udp", "paths": [{"path": "udp"}, {"path": "multihop"}, {"path": "relay"}], "rtt_ms": 7, "pinned": false},
            {"key": BOB, "path": "multihop", "paths": [{"path": "multihop"}], "pinned": false},
        ]});
        replies.pings = pings_of(&json!({"peers": [
            {"nickname": "alice", "rtt_ms": 90}, {"nickname": "bob", "rtt_ms": 40},
        ]}));
        let snapshot = tracker().snapshot(&replies, &at(0));
        let drawn: Vec<((usize, usize), Path)> = snapshot
            .links
            .iter()
            .map(|link| (link.ends, link.path))
            .collect();
        assert_eq!(
            drawn,
            [((0, 1), Path::Udp)],
            "the path in use, and a path through others alone is no link"
        );
        assert_eq!(
            snapshot.peers[1].ping,
            Some(7),
            "as the open connection measures it"
        );
        assert_eq!(
            snapshot.peers[2].ping,
            Some(40),
            "of a ping, with no measure"
        );
    }

    #[test]
    fn a_pinned_peer_with_an_open_direct_path_has_a_line() {
        let mut replies = replies(&[row("alice", ALICE, "udp"), row("bob", BOB, "udp")]);
        replies.topology = json!({
            "endpoints": [
                {"pubkey": ALICE, "endpoint": "ea"},
                {"pubkey": BOB, "endpoint": "eb"},
            ],
            "links": [
                {"key": ALICE, "endpoint": "ea", "path": "udp", "paths": [{"path": "udp"}, {"path": "multihop"}], "pinned": true},
                {"key": BOB, "endpoint": "eb", "path": "multihop", "paths": [{"path": "multihop"}], "pinned": true},
            ],
        });
        let snapshot = tracker().snapshot(&replies, &at(0));
        let drawn: Vec<((usize, usize), Path)> = snapshot
            .links
            .iter()
            .map(|link| (link.ends, link.path))
            .collect();
        assert_eq!(drawn, [((0, 1), Path::Udp)], "it dialed this node");
    }

    #[test]
    fn a_link_that_is_now_reached_through_others_loses_its_line() {
        let mut tracker = tracker();
        let direct = replies(&[row("alice", ALICE, "udp")]);
        assert_eq!(tracker.snapshot(&direct, &at(0)).links.len(), 1, "drawn");
        let mut through = direct;
        through.topology =
            json!({"links": [{"key": ALICE, "path": "multihop", "paths": [{"path": "multihop"}]}]});
        assert!(
            tracker.snapshot(&through, &at(2)).links.is_empty(),
            "alice did not answer, but this node reads its own link"
        );
    }

    #[test]
    fn a_peer_has_a_pane_only_with_a_block_of_the_host_of_a_screen_in_rex() {
        let block = "block:01a2c9f8-f045-7d56-b5e6-2755cb699f10";
        let told = |entry: Value| {
            let mut replies = replies(&[row("alice", ALICE, "udp")]);
            replies.meta = json!({"document": {ALICE: entry}});
            replies
        };
        let here = told(json!({"host": "studio", "rex_block": block}));
        let pane = tracker().snapshot(&here, &at(0)).peers[1].pane;
        let pane = pane.map(|pane| pane.to_string());
        assert_eq!(pane.as_deref(), Some(block), "it can be shown here");
        for entry in [
            json!({"rex_block": block}),
            json!({"host": "laptop", "rex_block": block}),
            json!({"host": "studio"}),
            json!({"host": "studio", "rex_block": null}),
            json!({"host": "studio", "rex_block": 1}),
            json!({"host": "studio", "rex_block": format!("{block}\n")}),
            json!({"host": "studio", "rex_block": "--server=x"}),
        ] {
            let snapshot = tracker().snapshot(&told(entry.clone()), &at(0));
            assert_eq!(snapshot.peers[1].pane, None, "no pane to show: {entry}");
        }
        let mut outside = tracker();
        outside.viewer.rex_host = None;
        let snapshot = outside.snapshot(&here, &at(0));
        assert_eq!(snapshot.peers[1].pane, None, "the screen runs in no rex");
    }

    #[test]
    fn a_pane_that_2_members_name_has_no_icon() {
        let block = "block:01a2c9f8-f045-7d56-b5e6-2755cb699f10";
        let mine = json!({"host": "studio", "rex_block": block});
        let panes = |other: &str, entry: Value| {
            let mut replies = replies(&[row("alice", ALICE, "udp"), row("bob", BOB, "udp")]);
            let mut document = json!({ ALICE: mine });
            document[other] = entry;
            replies.meta = json!({ "document": document });
            let snapshot = tracker().snapshot(&replies, &at(0));
            let paned = snapshot.peers.iter().filter(|peer| peer.pane.is_some());
            paned.count()
        };
        assert_eq!(panes(BOB, mine.clone()), 0, "which of them runs there?");
        let id = block["block:".len()..].to_uppercase();
        let upper = json!({"host": "studio", "rex_block": format!("block:{id}")});
        assert_eq!(panes(BOB, upper), 0, "the same block in other letters");
        let elsewhere = json!({"host": "laptop", "rex_block": block});
        assert_eq!(panes(BOB, elsewhere), 0, "a claim is one from any host");
        assert_eq!(
            panes(CARL, mine.clone()),
            1,
            "the entry of one that left takes no icon"
        );
    }

    #[test]
    fn what_a_peer_says_about_itself_is_cleaned() {
        let mut replies = replies(&[row("al\u{1b}[2Jice", ALICE, "udp"), row("bob", BOB, "udp")]);
        replies.meta = json!({"document": {ALICE: {
            "model": "m\n1", "harness": "h\u{202e}",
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
        assert_eq!(alice.ping, None, "two answers of one name name no peer");
        assert_eq!(snapshot.peers[2].ping, Some(12), "one answer is bob's");
        assert_eq!(snapshot.peers[0].key, "00000000", "the start of the key");
    }

    #[test]
    fn a_broadcast_is_one_short_line_and_the_log_is_bounded() {
        let mut tracker = tracker();
        let peers = replies(&[row("alice", ALICE, "udp")]);
        tracker.snapshot(&peers, &at(0));
        let spoken = json!([
            {"type": "broadcast", "pubkey": ALICE, "author": "alice", "body": "hi\nsecond", "self": false,
                "ts": 86_401},
            {"type": "msg", "pubkey": ALICE, "author": "alice", "body": "private", "self": false},
        ]);
        for _ in 0..LOG_LINES * 10 {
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
            snapshot.log[0].time, "05:30:01",
            "the local time of its frame"
        );
    }

    const CARL: &str = "3333333333333333333333333333333333333333333333333333333333333333";
    const DORA: &str = "4444444444444444444444444444444444444444444444444444444444444444";
    const ABE: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const DIGEST: &str = "0123456789abcdef0123456789abcdef";

    fn told(peer: &str, role: &str, state: &str, age: u64) -> Value {
        json!({"digest": DIGEST, "peer": peer, "role": role, "state": state, "review": false,
            "overdue": false, "waiting": "nobody", "percent": null, "age_secs": age, "label": ""})
    }

    /// The round in which carl and dora answer with `tasks` and `paths` of a link between them.
    fn asked(carl: (&Value, &[&str]), dora: (&Value, &[&str])) -> Replies {
        let mut replies = replies(&[row("carl", CARL, "udp"), row("dora", DORA, "udp")]);
        let report = |(tasks, paths): (&Value, &[&str]), other: &str| {
            let used = paths.first();
            let links: Vec<Value> = used
                .map(|used| json!({"peer": other, "path": used}))
                .into_iter()
                .collect();
            serde_json::from_value(json!({"tasks": tasks, "cut": false, "links": links}))
                .expect("a report of this shape is what a daemon sends")
        };
        replies.telemetry = [
            (CARL.to_owned(), report(carl, DORA)),
            (DORA.to_owned(), report(dora, CARL)),
        ]
        .into();
        replies
    }

    #[test]
    fn both_parties_tell_one_task_and_the_worker_is_believed() {
        let mut sent = told(DORA, "sender", "TASK_STATE_WORKING", 4);
        sent["overdue"] = true.into();
        let mut done = told(CARL, "worker", "TASK_STATE_WORKING", 4);
        done["percent"] = 60.into();
        let replies = asked((&json!([sent]), &["relay"]), (&json!([done]), &["udp"]));
        let snapshot = tracker().snapshot(&replies, &at(20));
        let [task] = snapshot.tasks.as_slice() else {
            panic!("one task, not {:?}", snapshot.tasks);
        };
        assert_eq!((task.sender, task.worker), (1, 2), "carl gave it to dora");
        assert_eq!(task.percent, Some(60), "only the worker knows");
        assert_eq!(task.state, TaskState::Overdue, "only the sender can tell");
        assert!(
            snapshot.peers.iter().all(|peer| peer.reports_tasks),
            "both answered, and the observer has none to tell"
        );
        let link = snapshot.links.iter().find(|link| link.ends == (1, 2));
        assert_eq!(
            link.map(|link| link.path),
            Some(Path::Relay),
            "the end with the lower key is believed"
        );
        let mut topology = Topology::new(snapshot).expect("the parts agree");
        topology.mark_flow();
    }

    #[test]
    fn a_task_shows_its_label_on_the_screen_and_in_the_log() {
        let mut sent = told(DORA, "sender", "TASK_STATE_WORKING", 4);
        sent["label"] = "count the files".into();
        let mut done = told(CARL, "worker", "TASK_STATE_WORKING", 4);
        done["label"] = "count the files".into();
        let replies = asked((&json!([sent]), &["udp"]), (&json!([done]), &["udp"]));
        let mut tracker = tracker();
        let snapshot = tracker.snapshot(&replies, &at(20));
        assert_eq!(
            snapshot.tasks[0].label, "count the files",
            "the row says what was sent"
        );
        let logged = snapshot.log.iter().find(|event| event.action == "sent");
        assert_eq!(
            logged.map(|event| event.detail.as_str()),
            Some("count the files"),
            "the log says what was sent"
        );
    }

    #[test]
    fn a_member_that_tells_of_the_work_of_others_is_heard_about_itself_only() {
        let real = told(DORA, "sender", "TASK_STATE_COMPLETED", 4);
        // Dora claims the digest with a party that does not name it.
        let claimed = told(ABE, "worker", "TASK_STATE_FAILED", 4);
        let mut replies = asked((&json!([real]), &[]), (&json!([claimed]), &[]));
        replies.peers = json!({"peers": [
            row("abe", ABE, "udp"), row("carl", CARL, "udp"), row("dora", DORA, "udp"),
        ]});
        let snapshot = tracker().snapshot(&replies, &at(20));
        let tasks: Vec<(usize, usize, TaskState)> = snapshot
            .tasks
            .iter()
            .map(|task| (task.sender, task.worker, task.state))
            .collect();
        assert!(
            tasks.contains(&(2, 3, TaskState::Done)) && tasks.contains(&(1, 3, TaskState::Failed)),
            "two tasks, each as its teller has it: {tasks:?}"
        );
    }

    #[test]
    fn the_log_follows_a_task_and_a_silent_worker_adds_nothing() {
        let mut tracker = tracker();
        tracker.snapshot(&replies(&[]), &at(0));
        let empty = json!([]);
        let step = |carl: Value, dora: Value| asked((&carl, &["udp"]), (&dora, &["udp"]));
        let working = step(
            json!([told(DORA, "sender", "TASK_STATE_SUBMITTED", 1)]),
            json!([told(CARL, "worker", "TASK_STATE_WORKING", 1)]),
        );
        tracker.snapshot(&working, &at(20));
        let worker_missed = step(
            json!([told(DORA, "sender", "TASK_STATE_SUBMITTED", 6)]),
            empty.clone(),
        );
        tracker.snapshot(&worker_missed, &at(25));
        let finished = step(
            json!([told(DORA, "sender", "TASK_STATE_COMPLETED", 9)]),
            empty,
        );
        tracker.snapshot(&finished, &at(30));
        let changed = asked(
            (&json!([]), &["relay"]),
            (
                &json!([told(CARL, "worker", "TASK_STATE_WORKING", 9)]),
                &["udp"],
            ),
        );
        let last = tracker.snapshot(&changed, &at(35));
        let said: Vec<&str> = last.log.iter().map(|event| event.action).collect();
        let tasks_said: Vec<&str> = said
            .iter()
            .copied()
            .filter(|action| !matches!(*action, "joined" | "path"))
            .collect();
        assert_eq!(tasks_said, ["sent", "done"], "an end does not come undone");
        assert_eq!(said.last(), Some(&"path"), "carl reads another path now");
    }

    #[test]
    fn a_member_with_the_observer_role_is_an_observer_on_the_screen() {
        let mut other = row("carl", CARL, "udp");
        other["role"] = "observer".into();
        let replies = replies(&[other, row("dora", DORA, "udp")]);
        let snapshot = tracker().snapshot(&replies, &at(20));
        let watching: Vec<bool> = snapshot.peers.iter().map(|peer| peer.is_observer).collect();
        assert_eq!(watching, [true, true, false], "the viewer, carl and dora");
    }

    #[test]
    fn the_log_tells_how_the_task_of_a_member_that_left_ended() {
        let mut tracker = tracker();
        let mut sent = told(CARL, "sender", "TASK_STATE_WORKING", 1);
        let mut work = told(DORA, "worker", "TASK_STATE_WORKING", 1);
        sent["label"] = "count the files".into();
        work["label"] = "count the files".into();
        let mut both = asked((&json!([work]), &[]), (&json!([sent]), &[]));
        tracker.snapshot(&both, &at(20));
        // Dora, who gave the task, leaves, and carl ends it.
        work["state"] = "TASK_STATE_CANCELED".into();
        both.peers = json!({"peers": [row("carl", CARL, "udp")]});
        both.telemetry.remove(DORA);
        let carl = json!({"tasks": [work], "cut": false, "links": []});
        let carl = serde_json::from_value(carl).expect("a report");
        both.telemetry.insert(CARL.to_owned(), carl);
        let snapshot = tracker.snapshot(&both, &at(25));
        assert!(snapshot.tasks.is_empty(), "no card stands for dora");
        let ended = snapshot.log.iter().find(|event| event.action == "canceled");
        assert_eq!(
            ended.map(|event| (&event.actor, event.detail.as_str())),
            Some((&Actor::Peer(1), "count the files")),
            "carl stays, and dora left in the line before"
        );
    }

    #[test]
    fn an_observer_is_a_party_to_no_task() {
        let mut replies = asked(
            (&json!([told(DORA, "sender", "TASK_STATE_WORKING", 1)]), &[]),
            (&json!([]), &[]),
        );
        let mut watching = row("dora", DORA, "udp");
        watching["role"] = "observer".into();
        replies.peers = json!({"peers": [row("carl", CARL, "udp"), watching]});
        let snapshot = tracker().snapshot(&replies, &at(20));
        assert!(
            snapshot.tasks.is_empty(),
            "dora only watches: {:?}",
            snapshot.tasks
        );
    }

    #[test]
    fn one_task_logs_one_end() {
        let mut tracker = tracker();
        let mut sent = told(CARL, "sender", "TASK_STATE_WORKING", 1);
        let mut work = told(DORA, "worker", "TASK_STATE_WORKING", 1);
        tracker.snapshot(
            &asked((&json!([work]), &[]), (&json!([sent]), &[])),
            &at(20),
        );
        // The cancel of dora crosses the completion of carl.
        sent["state"] = "TASK_STATE_CANCELED".into();
        tracker.snapshot(
            &asked((&json!([work]), &[]), (&json!([sent]), &[])),
            &at(25),
        );
        work["state"] = "TASK_STATE_COMPLETED".into();
        let last = tracker.snapshot(
            &asked((&json!([work]), &[]), (&json!([sent]), &[])),
            &at(30),
        );
        let ends = last
            .log
            .iter()
            .filter(|event| matches!(event.action, "done" | "canceled"));
        assert_eq!(ends.count(), 1, "the first end that the screen heard of");
        assert_eq!(
            last.tasks[0].state,
            TaskState::Done,
            "the worker is believed"
        );
    }

    #[test]
    fn a_row_does_not_come_back_after_an_end() {
        let mut tracker = tracker();
        let done = json!([told(DORA, "sender", "TASK_STATE_COMPLETED", 9)]);
        let lost = json!([told(CARL, "worker", "TASK_STATE_WORKING", 9)]);
        let ended = asked((&done, &[]), (&lost, &[]));
        tracker.snapshot(&ended, &at(20));
        // Carl forgot the end, and dora never took it.
        let stale = asked((&json!([]), &[]), (&lost, &[]));
        let snapshot = tracker.snapshot(&stale, &at(90));
        assert!(snapshot.tasks.is_empty(), "{:?}", snapshot.tasks);
    }

    fn items_of(tasks: &Value) -> &[Value] {
        tasks.as_array().expect("a list of tasks")
    }

    fn invented(count: usize) -> Value {
        let tasks = (0..count).map(|index| {
            let mut task = told(DORA, "sender", "TASK_STATE_WORKING", 1);
            task["digest"] = format!("{index:032x}").into();
            task
        });
        let tasks: Vec<Value> = tasks.collect();
        tasks.into()
    }

    #[test]
    fn a_task_that_its_other_party_does_not_tell_makes_no_line() {
        let replies = asked((&invented(64), &[]), (&json!([]), &[]));
        let snapshot = tracker().snapshot(&replies, &at(20));
        assert_eq!(snapshot.tasks.len(), 64, "the rows are drawn");
        let sent = snapshot.log.iter().filter(|event| event.action == "sent");
        assert_eq!(sent.count(), 0, "dora answered, and knows of none");
    }

    #[test]
    fn one_teller_adds_a_few_task_lines_a_round() {
        let mut replies = asked((&invented(64), &[]), (&json!([]), &[]));
        replies.telemetry.remove(DORA);
        let snapshot = tracker().snapshot(&replies, &at(20));
        let sent = snapshot.log.iter().filter(|event| event.action == "sent");
        assert_eq!(sent.count(), TELLER_LINES, "carl cannot push the rest out");
    }

    #[test]
    fn two_members_that_tell_the_same_tasks_share_one_cap() {
        let worked: Vec<Value> = items_of(&invented(64))
            .iter()
            .map(|task| {
                let mut worked = told(DORA, "worker", "TASK_STATE_WORKING", 1);
                worked["digest"] = task["digest"].clone();
                worked
            })
            .collect();
        let given: Vec<Value> = items_of(&invented(64))
            .iter()
            .map(|task| {
                let mut given = told(CARL, "sender", "TASK_STATE_WORKING", 1);
                given["digest"] = task["digest"].clone();
                given
            })
            .collect();
        let replies = asked((&worked.into(), &[]), (&given.into(), &[]));
        let snapshot = tracker().snapshot(&replies, &at(20));
        let sent = snapshot.log.iter().filter(|event| event.action == "sent");
        assert_eq!(
            sent.count(),
            TELLER_LINES,
            "they name each other in all of them"
        );
    }

    #[test]
    fn one_teller_adds_a_few_path_lines_a_round() {
        let others: Vec<String> = (0..64).map(|index| format!("{:064x}", index + 1)).collect();
        let rows: Vec<Value> = others
            .iter()
            .map(|key| row(&key[60..], key, "udp"))
            .chain([row("carl", CARL, "udp")])
            .collect();
        let mut tracker = tracker();
        let mut round = |used: &str| {
            let links: Vec<Value> = others
                .iter()
                .map(|peer| json!({"peer": peer, "path": used}))
                .collect();
            let report = json!({"tasks": [], "cut": false, "links": links});
            let report: TelemetryReport =
                serde_json::from_value(report).expect("the shape that a daemon sends");
            let mut replies = replies(&rows);
            replies.telemetry = [(CARL.to_owned(), report)].into();
            let snapshot = tracker.snapshot(&replies, &at(0));
            let moved = snapshot.log.iter().filter(|event| event.action == "path");
            moved.count()
        };
        assert_eq!(round("udp"), 0, "the links are new");
        assert_eq!(
            round("relay"),
            TELLER_LINES,
            "carl cannot push the rest out"
        );
    }

    #[test]
    fn a_path_in_use_of_an_unknown_word_is_no_path_through_others() {
        let udp = json!({"path": "udp"});
        let multihop = json!({"path": "multihop"});
        let told =
            |used: &str, open: &Value| super::own_link(&json!({"path": used, "paths": open}));
        assert_eq!(
            told("pigeon", &json!([udp, multihop])),
            OwnLink::Unread,
            "udp can take the data, so it is no way over others"
        );
        assert_eq!(
            told("multihop", &json!([{"path": "pigeon"}, multihop])),
            OwnLink::Unread,
            "the other open path may be a direct one"
        );
        assert_eq!(
            told("multihop", &json!([multihop])),
            OwnLink::ThroughOthers,
            "nothing else is open"
        );
        assert_eq!(
            told("udp", &json!([])),
            OwnLink::Closed,
            "the daemon dropped it"
        );
    }

    #[test]
    fn a_link_of_an_unknown_path_keeps_no_earlier_line() {
        let mut tracker = tracker();
        let mut round = |used: &str| {
            let mut replies = replies(&[row("alice", ALICE, "udp")]);
            replies.topology =
                json!({"links": [{"key": ALICE, "path": used, "paths": [{"path": "udp"}]}]});
            let snapshot = tracker.snapshot(&replies, &at(0));
            let drawn = snapshot.links.iter().map(|link| link.path);
            let drawn: Vec<Path> = drawn.collect();
            drawn
        };
        assert_eq!(round("udp"), [Path::Udp], "a known word is drawn");
        assert_eq!(round("pigeon"), [], "udp would be a guess");
    }

    #[test]
    fn a_cut_report_denies_no_task() {
        let mut replies = asked((&invented(64), &[]), (&json!([]), &[]));
        let dora = replies.telemetry.get_mut(DORA).expect("dora answered");
        dora.cut = true;
        let snapshot = tracker().snapshot(&replies, &at(20));
        let sent = snapshot.log.iter().filter(|event| event.action == "sent");
        assert_eq!(sent.count(), TELLER_LINES, "dora can hold each of them");
    }

    #[test]
    fn the_memory_of_tasks_is_bounded() {
        let mut tracker = tracker();
        let tasks: Vec<Value> = (0..TASKS_SEEN * 10)
            .map(|index| {
                let mut task = told(DORA, "sender", "TASK_STATE_WORKING", 1);
                task["digest"] = format!("{index:032x}").into();
                task
            })
            .collect();
        let worked: Vec<Value> = tasks
            .iter()
            .map(|task| {
                let mut worked = told(CARL, "worker", "TASK_STATE_WORKING", 1);
                worked["digest"] = task["digest"].clone();
                worked
            })
            .collect();
        let replies = asked((&Value::from(tasks), &[]), (&Value::from(worked), &[]));
        let snapshot = tracker.snapshot(&replies, &at(20));
        assert_eq!(snapshot.tasks.len(), TASKS_SHOWN, "the screen has its cap");
        assert_eq!(tracker.tasks_seen.len(), TASKS_SEEN, "the oldest went");
        let sent = snapshot.log.iter().filter(|event| event.action == "sent");
        assert_eq!(sent.count(), TELLER_LINES, "the 2 parties have their share");
    }
}
