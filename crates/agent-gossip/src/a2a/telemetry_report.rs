use std::cmp::Reverse;
use std::time::{Duration, Instant};

use agent_gossip_topology::topology::{Computer, Place};
use habilis_network::embed::{EventLoopState, PathLabel, PeerLinkPath};
use habilis_network::protocol::{AuthorKey, MeshId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::a2a::a2a_app::A2aApp;
use crate::a2a::rpc_error::RpcError;
use crate::a2a::status_update_params::Progress;
use crate::a2a::task_record::{Review, TaskRecord, TaskRole};
use crate::a2a::{TaskId, TaskState, Waiting};
use crate::visibility;

/// The most tasks in one reply, and the most that an asker keeps of one.
pub(crate) const TASKS_MAX: usize = 64;

/// The most links in one reply, and the most that an asker keeps of one.
pub(crate) const LINKS_MAX: usize = 64;

/// The most bytes of the tasks and the links of one reply. The open tasks come first, so what
/// does not fit is the least to look at.
const REPLY_MAX_BYTES: usize = 32 * 1024;

/// How long a task that ended stays in the reply.
const ENDED_STAYS: Duration = Duration::from_secs(60);

const DIGEST_DOMAIN: &[u8] = b"agent-gossip/telemetry/task\0";
const DIGEST_BYTES: usize = 16;

/// The part of the node that reports a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PartyRole {
    Sender,
    Worker,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct TaskReport {
    /// Stands for the task id, which is the handle of a task and goes to its parties only. Both
    /// parties make the same digest.
    pub(crate) digest: String,
    /// The other party.
    pub(crate) peer: AuthorKey,
    pub(crate) role: PartyRole,
    pub(crate) state: TaskState,
    pub(crate) review: bool,
    pub(crate) overdue: bool,
    pub(crate) waiting: Waiting,
    pub(crate) percent: Option<u8>,
    /// From the start of the task to now, or to its end.
    pub(crate) age_secs: u64,
    pub(crate) label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PathKind {
    Udp,
    Webrtc,
    Relay,
}

pub(crate) const PATH_KINDS: usize = 3;

impl PathKind {
    /// A path that goes through other members is no direct link.
    fn of(label: PathLabel) -> Option<Self> {
        match label {
            PathLabel::Udp => Some(Self::Udp),
            PathLabel::Webrtc => Some(Self::Webrtc),
            PathLabel::Relay => Some(Self::Relay),
            // `PathLabel` is non_exhaustive, so a kind that the engine adds is not drawn until
            // it is named here.
            PathLabel::Multihop | _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LinkReport {
    pub(crate) peer: AuthorKey,
    /// The paths that are open to it.
    #[serde(deserialize_with = "known_items")]
    pub(crate) paths: Vec<PathReport>,
}

/// An open path of a link. It holds no address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PathReport {
    pub(crate) path: PathKind,
    /// How far away the other end is on it, when the node knows.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "place_word",
        deserialize_with = "word_place"
    )]
    pub(crate) place: Option<Place>,
}

/// An item of a list that does not read, such as a path of an odd word or a link with no key, is
/// left out: it does not cost the report, with its tasks.
fn known_items<'de, Item: DeserializeOwned, Source: Deserializer<'de>>(
    deserializer: Source,
) -> Result<Vec<Item>, Source::Error> {
    let told = Vec::<Value>::deserialize(deserializer)?;
    let items = told.into_iter();
    Ok(items
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect())
}

#[expect(
    clippy::ref_option,
    clippy::trivially_copy_pass_by_ref,
    reason = "serde gives the field by reference"
)]
fn place_word<S: Serializer>(place: &Option<Place>, serializer: S) -> Result<S::Ok, S::Error> {
    place.map(Place::label).serialize(serializer)
}

/// A word that names no place gives none, as [`word_computer`] does.
fn word_place<'de, Source: Deserializer<'de>>(
    deserializer: Source,
) -> Result<Option<Place>, Source::Error> {
    let told = Value::deserialize(deserializer)?;
    Ok(told.as_str().and_then(visibility::place_named))
}

/// What one node tells about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TelemetryReport {
    pub(crate) tasks: Vec<TaskReport>,
    /// Whether a task was left out of `tasks`, so that one that is not there can still be one.
    pub(crate) cut: bool,
    #[serde(deserialize_with = "known_items")]
    pub(crate) links: Vec<LinkReport>,
    /// The kind of the computer of the node, when it knows.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "computer_word",
        deserialize_with = "word_computer"
    )]
    pub(crate) computer: Option<Computer>,
}

#[expect(
    clippy::ref_option,
    clippy::trivially_copy_pass_by_ref,
    reason = "serde gives the field by reference"
)]
fn computer_word<S: Serializer>(
    computer: &Option<Computer>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    computer.map(Computer::label).serialize(serializer)
}

/// A word that names no kind gives none: an odd value of a peer does not cost the whole report.
fn word_computer<'de, Source: Deserializer<'de>>(
    deserializer: Source,
) -> Result<Option<Computer>, Source::Error> {
    let told = Value::deserialize(deserializer)?;
    let kinds = [
        Computer::Laptop,
        Computer::Desktop,
        Computer::Mini,
        Computer::Tower,
        Computer::Server,
    ];
    let mut kinds = kinds.into_iter();
    Ok(kinds.find(|kind| told.as_str() == Some(kind.label())))
}

/// The answer to a `mesh/telemetry.get` of a member.
pub(crate) fn answer(
    state: &EventLoopState,
    app: &A2aApp,
    mesh: &MeshId,
) -> Result<Value, RpcError> {
    let links = direct_links(state);
    let now = Instant::now();
    let report = TelemetryReport {
        computer: app.computer(),
        ..report(&app.tasks, links, mesh, now)
    };
    serde_json::to_value(report).map_err(|error| RpcError::invalid_params(&error.to_string()))
}

fn direct_links(state: &EventLoopState) -> Vec<LinkReport> {
    let connected = state.topology_snapshot().peers;
    let snapshot = state.roster_snapshot();
    let live = snapshot.peers.iter().filter(|entry| !entry.quiet);
    links_of(live.map(|entry| entry.key), |key| {
        let link = connected.iter().find(|link| link.key == Some(*key))?;
        Some(link.paths.iter().map(open_path).collect())
    })
}

/// A path as the engine tells it: its kind and its place.
type Open = (PathLabel, Option<Place>);

fn open_path(open: &PeerLinkPath) -> Open {
    let place = open
        .place
        .and_then(|place| visibility::place_named(place.as_str()));
    (open.path, place)
}

/// The links are found by key: a member chooses its nickname, so 2 members can have one.
fn links_of(
    members: impl Iterator<Item = AuthorKey>,
    open: impl Fn(&AuthorKey) -> Option<Vec<Open>>,
) -> Vec<LinkReport> {
    let links = members.filter_map(|peer| {
        let paths = direct_paths(&open(&peer)?)?;
        Some(LinkReport { peer, paths })
    });
    links.take(LINKS_MAX).collect()
}

/// The open paths of a direct link, also to a pinned peer: it has one when it dialed this node.
fn direct_paths(open: &[Open]) -> Option<Vec<PathReport>> {
    let direct = open.iter().filter_map(|&(label, place)| {
        let path = PathKind::of(label)?;
        Some(PathReport { path, place })
    });
    let paths: Vec<PathReport> = direct.collect();
    (!paths.is_empty()).then_some(paths)
}

fn digest_of(mesh: &MeshId, task: &TaskId) -> String {
    use std::fmt::Write as _;

    let mut hash = Sha256::new();
    hash.update(DIGEST_DOMAIN);
    hash.update(mesh.as_str());
    hash.update([0]);
    hash.update(task.as_str());
    let digest = hash.finalize();
    let mut text = String::with_capacity(DIGEST_BYTES * 2);
    for byte in digest.iter().take(DIGEST_BYTES) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

pub(crate) fn is_digest(text: &str) -> bool {
    text.len() == DIGEST_BYTES * 2 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// What all rows of one reply have in common.
struct Asked<'reply> {
    mesh: &'reply MeshId,
    now: Instant,
}

impl Asked<'_> {
    fn row(&self, id: &TaskId, record: &TaskRecord) -> TaskReport {
        let phase = record.phase;
        let end = if phase.is_ended() {
            record.last_activity
        } else {
            self.now
        };
        let percent = record.shown_progress.map(Progress::percent);
        let age = end.saturating_duration_since(record.opened);
        let label = record.label.clone();
        let age_secs = age.as_secs();
        TaskReport {
            digest: digest_of(self.mesh, id),
            peer: record.peer_key,
            role: match record.role {
                TaskRole::Initiator => PartyRole::Sender,
                TaskRole::Receiver => PartyRole::Worker,
            },
            state: phase.state(),
            review: phase.review() == Review::Awaiting,
            overdue: !phase.is_ended() && record.overdue_alarms > 0,
            waiting: phase.waiting(),
            percent,
            age_secs,
            label,
        }
    }
}

fn report(
    tasks: &std::collections::HashMap<TaskId, TaskRecord>,
    links: Vec<LinkReport>,
    mesh: &MeshId,
    now: Instant,
) -> TelemetryReport {
    let mut shown: Vec<(&TaskId, &TaskRecord)> = tasks
        .iter()
        .filter(|(_, record)| {
            !record.phase.is_ended()
                || now.saturating_duration_since(record.last_activity) <= ENDED_STAYS
        })
        .collect();
    // The open ones first, and among equals the newest.
    shown
        .sort_by_key(|(id, record)| (record.phase.is_ended(), Reverse(record.opened), id.as_str()));
    let held = shown.len();
    shown.truncate(TASKS_MAX);
    let mut room = REPLY_MAX_BYTES;
    let links = fitting(links.into_iter(), &mut room);
    let asked = Asked { mesh, now };
    let rows = shown.into_iter().map(|(id, record)| asked.row(id, record));
    let told = fitting(rows, &mut room);
    TelemetryReport {
        cut: told.len() < held,
        tasks: told,
        links,
        computer: None,
    }
}

/// The rows that fit in the `room` that is left, in their order.
fn fitting<T: Serialize>(rows: impl Iterator<Item = T>, room: &mut usize) -> Vec<T> {
    let mut kept = Vec::new();
    for row in rows {
        let size = serde_json::to_string(&row).map_or(usize::MAX, |text| text.len() + 1);
        let Some(left) = room.checked_sub(size) else {
            break;
        };
        *room = left;
        kept.push(row);
    }
    kept
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use agent_gossip_topology::topology::{Computer, Place};
    use habilis_network::embed::PathLabel;
    use habilis_network::protocol::{
        AuthorKey, Identity, Mesh, MeshConfig, MeshId, MeshName, Nickname, Password, Seed,
    };

    use super::{
        ENDED_STAYS, LINKS_MAX, LinkReport, Open, PathKind, PathReport, REPLY_MAX_BYTES, TASKS_MAX,
        TelemetryReport, digest_of, direct_paths, links_of, report,
    };
    use crate::a2a::task_phase::TaskPhase;
    use crate::a2a::task_record::{TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState};

    fn mesh() -> Mesh {
        let config = MeshConfig::resolve(&[], None, &[]).expect("a loopback mesh");
        let name = MeshName::try_new("chat").expect("a short plain name");
        Mesh::try_new(Seed::new([4u8; 32]), name, config).expect("the config is consistent")
    }

    #[test]
    fn an_odd_computer_of_a_peer_costs_that_field_only() {
        let read = |computer: serde_json::Value| {
            let reply =
                serde_json::json!({"tasks": [], "cut": true, "links": [], "computer": computer});
            let report: TelemetryReport =
                serde_json::from_value(reply).expect("the rest of the report is good");
            assert!(report.cut, "the rest is read");
            report.computer
        };
        assert_eq!(
            read("laptop".into()),
            Some(Computer::Laptop),
            "a known word"
        );
        for odd in ["toaster".into(), 7.into(), serde_json::Value::Null] {
            assert_eq!(read(odd), None, "no kind of computer");
        }
        let none = serde_json::to_string(&TelemetryReport::default()).expect("it serializes");
        assert!(!none.contains("computer"), "absent when not known: {none}");
    }

    /// A path with no round trip and no place.
    fn bare(label: PathLabel) -> Open {
        (label, None)
    }

    fn told(path: PathKind) -> PathReport {
        PathReport { path, place: None }
    }

    #[test]
    fn an_odd_place_of_a_path_costs_that_field_only() {
        let read = |path: serde_json::Value| -> PathReport {
            serde_json::from_value(path).expect("the path is good")
        };
        let good = read(serde_json::json!({"path": "udp", "place": "local"}));
        assert_eq!(good.place, Some(Place::Local), "it is read");
        for odd in [serde_json::json!("far"), serde_json::json!(-1)] {
            let report = read(serde_json::json!({"path": "udp", "place": odd}));
            assert_eq!(report, told(PathKind::Udp), "a peer can say {odd}");
        }
        let written = serde_json::to_string(&told(PathKind::Udp)).expect("it serializes");
        assert_eq!(written, r#"{"path":"udp"}"#, "absent when not known");
    }

    #[test]
    fn an_odd_path_costs_that_path_only() {
        let read = |paths: serde_json::Value| -> Vec<PathReport> {
            let link = serde_json::json!({"peer": "a".repeat(64), "paths": paths});
            let report = serde_json::json!({"tasks": [], "cut": true, "links": [link]});
            let report: TelemetryReport =
                serde_json::from_value(report).expect("the rest of the report holds");
            assert!(report.cut, "what it says beside the path is kept");
            report
                .links
                .into_iter()
                .flat_map(|told| told.paths)
                .collect()
        };
        let mixed = serde_json::json!([{"path": "pigeon"}, {"path": "udp"}, "relay", 7]);
        assert_eq!(read(mixed), [told(PathKind::Udp)], "the good one stays");
        assert_eq!(read(serde_json::json!(["udp", "relay"])), [], "plain words");
    }

    #[test]
    fn a_link_that_does_not_read_costs_that_link_only() {
        let good = serde_json::json!({"peer": "a".repeat(64), "paths": [{"path": "udp"}]});
        let odd = [
            serde_json::json!({"peer": "b".repeat(64), "paths": "udp"}),
            serde_json::json!({"peer": "c".repeat(64)}),
            serde_json::json!({"peer": "no key", "paths": []}),
            serde_json::json!({"paths": []}),
            serde_json::json!("udp"),
        ];
        for link in odd {
            let report = serde_json::json!({"tasks": [], "cut": true, "links": [link, good]});
            let report: TelemetryReport =
                serde_json::from_value(report).expect("the rest of the report holds");
            assert!(report.cut, "what it says beside the links is kept");
            let paths: Vec<usize> = report.links.iter().map(|told| told.paths.len()).collect();
            assert_eq!(paths, [1], "only the good one stays beside {link}");
        }
    }

    #[test]
    fn a_direct_path_keeps_its_place() {
        let open = [(PathLabel::Udp, Some(Place::Network))];
        let wanted = PathReport {
            path: PathKind::Udp,
            place: Some(Place::Network),
        };
        assert_eq!(
            direct_paths(&open),
            Some(vec![wanted]),
            "as the engine told"
        );
    }

    #[test]
    fn a_link_report_names_each_open_direct_path() {
        let open = [PathLabel::Udp, PathLabel::Multihop, PathLabel::Relay].map(bare);
        assert_eq!(
            direct_paths(&open),
            Some(vec![told(PathKind::Udp), told(PathKind::Relay)]),
            "a path through others is no direct link"
        );
        assert_eq!(direct_paths(&[bare(PathLabel::Multihop)]), None, "no other");
    }

    #[test]
    fn each_member_gets_the_link_of_its_own_key() {
        let (one, two) = (AuthorKey::from([1; 32]), AuthorKey::from([2; 32]));
        let links = links_of([one, two].into_iter(), |key| {
            (*key == two).then(|| vec![bare(PathLabel::Udp)])
        });
        let only_two = LinkReport {
            peer: two,
            paths: vec![told(PathKind::Udp)],
        };
        assert_eq!(links, [only_two], "the first has no link of its own");
    }

    fn open_gossip() -> MeshId {
        mesh()
            .to_string()
            .parse()
            .expect("a mesh writes its own id")
    }

    fn password_gossip() -> MeshId {
        let mut mesh = mesh();
        mesh.set_password(Password::new("hunter2".to_owned()));
        mesh.to_string().parse().expect("a mesh writes its own id")
    }

    fn invite_gossip() -> MeshId {
        let mut mesh = mesh();
        mesh.set_invite();
        mesh.to_string().parse().expect("a mesh writes its own id")
    }

    fn record(state: TaskState, opened: Instant) -> TaskRecord {
        let peer = (
            Identity::generate().author_key(),
            Nickname::from("calm-otter"),
        );
        let phase = TaskPhase::of_state(state);
        let mut record = TaskRecord::open(
            peer,
            (TaskRole::Receiver, phase),
            opened,
            "a task".to_owned(),
        );
        record.label = "count the files".to_owned();
        record
    }

    #[test]
    fn a_task_is_named_in_every_gossip() {
        let now = Instant::now();
        let tasks = HashMap::from([(TaskId::random(), record(TaskState::Working, now))]);
        for mesh in [open_gossip(), password_gossip(), invite_gossip()] {
            let told = report(&tasks, Vec::new(), &mesh, now);
            assert_eq!(told.tasks[0].label, "count the files", "{mesh:?}");
        }
    }

    #[test]
    fn the_reply_holds_no_task_id() {
        let now = Instant::now();
        let id = TaskId::random();
        let tasks = HashMap::from([(id.clone(), record(TaskState::Working, now))]);
        let mesh = invite_gossip();
        let reply = serde_json::to_string(&report(&tasks, Vec::new(), &mesh, now))
            .expect("a report serializes");
        assert!(!reply.contains(id.as_str()), "the id is a handle: {reply}");
        assert_ne!(
            digest_of(&mesh, &id),
            digest_of(&open_gossip(), &id),
            "the digest of one gossip says nothing in another"
        );
        assert_eq!(digest_of(&mesh, &id).len(), 32, "16 bytes in hex");
    }

    #[test]
    fn open_tasks_come_first_and_old_ends_are_left_out() {
        let start = Instant::now();
        let now = start + ENDED_STAYS * 3;
        let mut tasks = HashMap::new();
        let mut old = record(TaskState::Completed, start);
        old.last_activity = start;
        tasks.insert(TaskId::random(), old);
        let mut fresh = record(TaskState::Completed, start);
        fresh.last_activity = start + ENDED_STAYS * 2 + Duration::from_secs(30);
        tasks.insert(TaskId::random(), fresh);
        tasks.insert(TaskId::random(), record(TaskState::Working, start));

        let reply = report(&tasks, Vec::new(), &open_gossip(), now);
        let states: Vec<TaskState> = reply.tasks.iter().map(|task| task.state).collect();
        assert_eq!(
            states,
            [TaskState::Working, TaskState::Completed],
            "the older end is past its minute"
        );
        assert_eq!(
            reply.tasks[0].age_secs,
            (ENDED_STAYS * 3).as_secs(),
            "an open task ages until now"
        );
        assert_eq!(
            reply.tasks[1].age_secs,
            (ENDED_STAYS * 2).as_secs() + 30,
            "an ended task stops at its end"
        );
    }

    #[test]
    fn a_reply_says_when_a_task_was_left_out() {
        let now = Instant::now();
        let held = |count: usize| {
            let tasks = (0..count).map(|_| (TaskId::random(), record(TaskState::Working, now)));
            report(&tasks.collect(), Vec::new(), &open_gossip(), now).cut
        };
        assert!(!held(TASKS_MAX), "all of them fit");
        assert!(held(TASKS_MAX + 1), "1 more than a reply holds");
    }

    #[test]
    fn a_reply_has_a_cap_on_its_tasks_and_its_bytes() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        for _ in 0..TASKS_MAX * 10 {
            let mut long = record(TaskState::Working, now);
            long.label = "\u{1f600}".repeat(super::super::tuning::TASK_LABEL_MAX_CHARS);
            tasks.insert(TaskId::random(), long);
        }
        let link = LinkReport {
            peer: Identity::generate().author_key(),
            paths: vec![told(PathKind::Udp)],
        };
        let links = vec![link; LINKS_MAX];
        let reply = report(&tasks, links, &invite_gossip(), now);
        assert!(reply.tasks.len() <= TASKS_MAX, "the count is capped");
        assert!(reply.cut, "the reply says that tasks are missing");
        assert!(!reply.tasks.is_empty(), "some tasks fit beside the links");
        let bytes = serde_json::to_string(&reply)
            .expect("a report serializes")
            .len();
        assert!(
            bytes <= REPLY_MAX_BYTES + 32,
            "{bytes} bytes: the frame around the rows is all that is over"
        );
    }
}
