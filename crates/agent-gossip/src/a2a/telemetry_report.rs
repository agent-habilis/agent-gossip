use std::cmp::Reverse;
use std::time::{Duration, Instant};

use habilis_network::embed::{EventLoopState, PathLabel};
use habilis_network::protocol::{AuthorKey, LockedMesh, MeshId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::a2a::a2a_app::A2aApp;
use crate::a2a::rpc_error::RpcError;
use crate::a2a::status_update_params::{Progress, clean_label};
use crate::a2a::task_record::{Review, TaskRecord, TaskRole};
use crate::a2a::{TaskId, TaskState, Waiting};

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PathKind {
    Udp,
    Webrtc,
    Relay,
}

impl PathKind {
    /// A path that goes through other members is no direct link.
    fn of(label: PathLabel) -> Option<Self> {
        match label {
            PathLabel::Udp => Some(Self::Udp),
            PathLabel::Webrtc => Some(Self::Webrtc),
            PathLabel::Relay => Some(Self::Relay),
            PathLabel::Multihop | _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LinkReport {
    pub(crate) peer: AuthorKey,
    /// The paths that are open to it.
    pub(crate) paths: Vec<PathKind>,
}

/// What one node tells about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TelemetryReport {
    pub(crate) tasks: Vec<TaskReport>,
    pub(crate) links: Vec<LinkReport>,
}

/// The answer to a `mesh/telemetry.get` of a member.
pub(crate) fn answer(
    state: &EventLoopState,
    app: &A2aApp,
    mesh: &MeshId,
) -> Result<Value, RpcError> {
    let links = direct_links(state);
    let now = Instant::now();
    let report = report(&app.tasks, links, mesh, now);
    serde_json::to_value(report).map_err(|error| RpcError::invalid_params(&error.to_string()))
}

fn direct_links(state: &EventLoopState) -> Vec<LinkReport> {
    let connected = state.topology_snapshot().peers;
    let snapshot = state.roster_snapshot();
    let links = snapshot.peers.iter().filter_map(|entry| {
        let known = state.peer_endpoint(&entry.nickname);
        let endpoint = known.filter(|_| !entry.quiet)?.to_string();
        let link = connected.iter().find(|link| link.endpoint == endpoint)?;
        Some(LinkReport {
            peer: entry.key,
            paths: direct_paths(&link.paths, link.pinned)?,
        })
    });
    links.take(LINKS_MAX).collect()
}

/// The open paths of a direct link. A pinned peer is reached through others, so it has none.
fn direct_paths(open: &[PathLabel], is_pinned: bool) -> Option<Vec<PathKind>> {
    let kinds = open.iter().filter_map(|label| PathKind::of(*label));
    let paths: Vec<PathKind> = kinds.collect();
    (!is_pinned && !paths.is_empty()).then_some(paths)
}

/// Whether the reply names what a task is about. It is a matter of the gossip of this node, never
/// of what the asker says.
pub(crate) fn labels_shown(mesh: &MeshId) -> bool {
    let parsed: Result<LockedMesh, _> = mesh.as_str().parse();
    parsed.is_ok_and(|own| own.requires_password() || own.requires_invite())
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

/// What all rows of one reply have in common.
struct Asked<'reply> {
    mesh: &'reply MeshId,
    is_labeled: bool,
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
        let named = record.label.as_deref().filter(|_| self.is_labeled);
        let label = named.and_then(clean_label);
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
    shown.truncate(TASKS_MAX);
    let mut room = REPLY_MAX_BYTES;
    let links = fitting(links.into_iter(), &mut room);
    let asked = Asked {
        mesh,
        is_labeled: labels_shown(mesh),
        now,
    };
    let rows = shown.into_iter().map(|(id, record)| asked.row(id, record));
    TelemetryReport {
        tasks: fitting(rows, &mut room),
        links,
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

    use habilis_network::embed::PathLabel;
    use habilis_network::protocol::{
        Identity, Mesh, MeshConfig, MeshId, MeshName, Nickname, Password, Seed,
    };

    use super::{
        ENDED_STAYS, LINKS_MAX, LinkReport, PartyRole, PathKind, REPLY_MAX_BYTES, TASKS_MAX,
        digest_of, direct_paths, labels_shown, report,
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
    fn a_link_report_names_each_open_direct_path() {
        let open = [PathLabel::Udp, PathLabel::Multihop, PathLabel::Relay];
        assert_eq!(
            direct_paths(&open, false),
            Some(vec![PathKind::Udp, PathKind::Relay]),
            "a path through others is no direct link"
        );
        assert_eq!(
            direct_paths(&[PathLabel::Multihop], false),
            None,
            "no other"
        );
        assert_eq!(direct_paths(&open, true), None, "a pinned peer");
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
        let mut record = TaskRecord::open(peer, TaskRole::Receiver, phase, opened);
        record.label = Some("count the files".to_owned());
        record
    }

    #[test]
    fn a_task_is_named_only_where_the_gossip_keeps_strangers_out() {
        assert!(!labels_shown(&open_gossip()), "anyone can join with the id");
        assert!(
            labels_shown(&password_gossip()),
            "strangers lack the secret"
        );
        assert!(labels_shown(&invite_gossip()), "strangers lack a ticket");

        let now = Instant::now();
        let tasks = HashMap::from([(TaskId::random(), record(TaskState::Working, now))]);
        let open = report(&tasks, Vec::new(), &open_gossip(), now);
        assert_eq!(open.tasks[0].label, None, "an open gossip hears no label");
        assert_eq!(open.tasks[0].role, PartyRole::Worker, "a received task");
        let closed = report(&tasks, Vec::new(), &password_gossip(), now);
        assert_eq!(
            closed.tasks[0].label.as_deref(),
            Some("count the files"),
            "only members are in such a gossip"
        );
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
    fn a_reply_has_a_cap_on_its_tasks_and_its_bytes() {
        let now = Instant::now();
        let mut tasks = HashMap::new();
        for _ in 0..TASKS_MAX * 10 {
            let mut long = record(TaskState::Working, now);
            long.label = Some("\u{1f600}".repeat(200));
            tasks.insert(TaskId::random(), long);
        }
        let link = LinkReport {
            peer: Identity::generate().author_key(),
            paths: vec![PathKind::Udp],
        };
        let links = vec![link; LINKS_MAX];
        let reply = report(&tasks, links, &invite_gossip(), now);
        assert!(reply.tasks.len() <= TASKS_MAX, "the count is capped");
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
