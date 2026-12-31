use std::collections::{BTreeMap, HashMap};

use agent_gossip_topology::topology::TaskState as Shown;

use crate::a2a::telemetry_report::{PartyRole, TaskReport, TelemetryReport};
use crate::a2a::{TaskState, Waiting};
use crate::merged_claim::MergedClaim;

/// One task, whoever told it. Two answers are about one task only when they name the same digest
/// and each other: a member that tells of the work of others is heard about itself only.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LiveTask {
    pub(crate) digest: String,
    pub(crate) sender: String,
    pub(crate) worker: String,
}

/// A task as the answers of a round tell it.
pub(crate) struct Told<'report> {
    pub(crate) claim: MergedClaim<&'report TaskReport>,
    pub(crate) label: &'report str,
    /// Who told it, when only one of its two parties did.
    pub(crate) teller: Option<&'report str>,
}

/// The tasks in the reports of a round, by the key of who reports.
pub(crate) fn merged(reports: &HashMap<String, TelemetryReport>) -> BTreeMap<LiveTask, Told<'_>> {
    let mut tasks: BTreeMap<LiveTask, Told<'_>> = BTreeMap::new();
    let all = reports
        .iter()
        .flat_map(|(reporter, report)| report.tasks.iter().map(move |task| (reporter, task)));
    for (reporter, task) in all {
        let peer = task.peer.to_string();
        if peer == *reporter {
            continue;
        }
        let by_worker = task.role == PartyRole::Worker;
        let (sender, worker) = if by_worker {
            (peer, reporter.clone())
        } else {
            (reporter.clone(), peer)
        };
        let key = LiveTask {
            digest: task.digest.clone(),
            sender,
            worker,
        };
        let claim = MergedClaim::of(is_ended(task.state), by_worker, task.overdue, task);
        let label = task.label.as_str();
        tasks
            .entry(key)
            .and_modify(|told| {
                told.claim = told.claim.join(claim);
                told.label = told.label.max(label);
                told.teller = told.teller.filter(|first| first == reporter);
            })
            .or_insert(Told {
                claim,
                label,
                teller: Some(reporter),
            });
    }
    tasks
}

fn is_ended(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Completed | TaskState::Failed | TaskState::Canceled | TaskState::Rejected
    )
}

/// The state as the task list of the plugins names it.
pub(crate) fn shown_state(claim: MergedClaim<&TaskReport>) -> Shown {
    let task = claim.row();
    match task.state {
        TaskState::Completed => Shown::Done,
        TaskState::Failed | TaskState::Rejected => Shown::Failed,
        TaskState::Canceled => Shown::Canceled,
        TaskState::InputRequired | TaskState::AuthRequired if task.review => Shown::Result,
        TaskState::InputRequired | TaskState::AuthRequired => Shown::Question,
        TaskState::Unspecified | TaskState::Submitted | TaskState::Working => {
            if task.waiting == Waiting::User {
                Shown::WaitingUser
            } else if claim.is_overdue() {
                Shown::Overdue
            } else if task.waiting == Waiting::Initiator {
                Shown::Parked
            } else if task.state == TaskState::Working {
                Shown::Working
            } else {
                Shown::Waiting
            }
        }
    }
}

/// The links that an end of each tells, with the path that the end with the lower key reads. A
/// path that nobody can read is not told, so it never takes the place of a known one.
#[derive(Default)]
pub(crate) struct LinkClaims<Route> {
    by_ends: BTreeMap<(String, String), (String, Route)>,
}

impl<Route: Copy> LinkClaims<Route> {
    pub(crate) fn new() -> Self {
        Self {
            by_ends: BTreeMap::new(),
        }
    }

    pub(crate) fn hear(&mut self, teller: &str, other: &str, path: Route) {
        if teller == other {
            return;
        }
        let ends = if teller < other {
            (teller.to_owned(), other.to_owned())
        } else {
            (other.to_owned(), teller.to_owned())
        };
        let claim = self
            .by_ends
            .entry(ends)
            .or_insert_with(|| (teller.to_owned(), path));
        if teller < claim.0.as_str() {
            *claim = (teller.to_owned(), path);
        }
    }

    /// Each link: its ends, who is believed, and the path.
    pub(crate) fn told(&self) -> impl Iterator<Item = (&(String, String), &str, Route)> {
        self.by_ends
            .iter()
            .map(|(ends, (teller, path))| (ends, teller.as_str(), *path))
    }
}
