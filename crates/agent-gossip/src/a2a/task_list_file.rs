use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::a2a::TaskId;
use crate::a2a::status_update_params::Progress;
use crate::a2a::task_record::{TaskRecord, TaskRole};

/// The most tasks the file lists, newest first. A status line has room for a few rows, and the
/// task table holds terminal records for two minutes after they close (the plugins' window for a
/// finished task too), so open tasks past this many are left out, oldest first.
pub(crate) const TASK_LIST_CAP: usize = 16;

/// The task list of a daemon, kept for a status line beside the state file and named in it as
/// `tasks_file`. The engine writes the state file on its own schedule and takes the app's fields
/// only once, at start, so a list that changes with every leg lives in a file of its own, which
/// the app rewrites the moment the list changes.
pub(crate) struct TaskListFile {
    path: PathBuf,
    /// The document last written, so an unchanged list costs no write. At most [`TASK_LIST_CAP`]
    /// rows of capped labels.
    written: Option<String>,
    /// A digest of the task table the last refresh saw. The daemon refreshes on every loop turn,
    /// and most turns change no task: an equal digest skips the sort and the render.
    seen: Option<u64>,
    /// One fixed pairing of the two clocks, so a task's `updated` is the same number on every
    /// write and does not wobble a write by rounding.
    anchor: (Instant, u64),
}

#[derive(Serialize, Hash)]
struct Row<'record> {
    id: &'record str,
    peer: String,
    direction: Direction,
    label: Option<&'record str>,
    state: &'static str,
    /// Whether an `input-required` task waits on the sender's review of an artifact rather than
    /// on an answer to a question. The plugins show the two differently.
    review: bool,
    progress: Option<u8>,
    updated: u64,
}

#[derive(Serialize, Hash)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Sent,
    Received,
}

impl TaskListFile {
    pub(crate) fn new(path: PathBuf) -> Self {
        let unix_now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        Self {
            path,
            written: None,
            seen: None,
            anchor: (Instant::now(), unix_now),
        }
    }

    /// Where the list lives next to a state file: `<nick>.state.json` gives
    /// `<nick>.tasks.json`, and any other `<name>.json` gives `<name>.tasks.json`.
    pub(crate) fn beside(state_file: &Path) -> PathBuf {
        let name = state_file.file_name().unwrap_or_default().to_string_lossy();
        let stem = name
            .strip_suffix(".state.json")
            .or_else(|| name.strip_suffix(".json"))
            .unwrap_or(&name);
        state_file.with_file_name(format!("{stem}.tasks.json"))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Rewrites the file when the list differs from the one last written. A failed write is
    /// tried again on the next change: a stale status line must not stop the daemon.
    pub(crate) fn refresh(&mut self, tasks: &HashMap<TaskId, TaskRecord>) {
        let digest = self.digest(tasks);
        if self.seen == Some(digest) && self.written.is_some() {
            return;
        }
        self.seen = Some(digest);
        let document = self.render(tasks);
        if self.written.as_deref() == Some(document.as_str()) {
            return;
        }
        // Task labels are the user's words, so the file is private, as the state file is.
        if crate::private_file::write(&self.path, &document).is_ok() {
            self.written = Some(document);
        }
    }

    /// Deletes the file on a clean stop, as the engine does the state file.
    pub(crate) fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }

    fn render(&self, tasks: &HashMap<TaskId, TaskRecord>) -> String {
        let mut records: Vec<(&TaskId, &TaskRecord)> = tasks.iter().collect();
        // Newest first, the id breaking a tie so the order never follows the map's.
        records.sort_by(|(left_id, left), (right_id, right)| {
            let newer = right.last_skill_activity.cmp(&left.last_skill_activity);
            newer.then_with(|| left_id.as_str().cmp(right_id.as_str()))
        });
        records.truncate(TASK_LIST_CAP);
        let rows: Vec<Row<'_>> = records
            .into_iter()
            .map(|(id, record)| self.row(id, record))
            .collect();
        serde_json::json!({ "tasks": rows }).to_string()
    }

    /// A digest of every row, the same whatever the map's order. Hashed from [`Self::row`], so a
    /// field a row gains cannot be missed here.
    fn digest(&self, tasks: &HashMap<TaskId, TaskRecord>) -> u64 {
        let rows = tasks.iter().map(|(id, record)| {
            let mut hasher = DefaultHasher::new();
            self.row(id, record).hash(&mut hasher);
            hasher.finish()
        });
        rows.fold(tasks.len() as u64, u64::wrapping_add)
    }

    fn row<'record>(&self, id: &'record TaskId, record: &'record TaskRecord) -> Row<'record> {
        let (anchor_instant, anchor_unix) = self.anchor;
        let at = record.last_skill_activity;
        let updated: u64 = if at >= anchor_instant {
            anchor_unix + at.duration_since(anchor_instant).as_secs()
        } else {
            anchor_unix.saturating_sub(anchor_instant.duration_since(at).as_secs())
        };
        Row {
            id: id.as_str(),
            peer: record.peer.to_string(),
            direction: match record.role {
                TaskRole::Initiator => Direction::Sent,
                TaskRole::Receiver => Direction::Received,
            },
            label: record.label.as_deref(),
            state: record.state.friendly_name(),
            review: record.review,
            progress: record.shown_progress.map(Progress::percent),
            updated,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use habilis_network::protocol::{Identity, Nickname};

    use super::{TASK_LIST_CAP, TaskListFile};
    use crate::a2a::task_record::{TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState};

    fn record(role: TaskRole, state: TaskState, label: &str, at: Instant) -> TaskRecord {
        let peer = (
            Identity::generate().author_key(),
            Nickname::from("calm-otter"),
        );
        let mut record = TaskRecord::open(peer, role, state, at);
        record.label = Some(label.to_owned());
        record
    }

    fn list_of(file: &TaskListFile, tasks: &HashMap<TaskId, TaskRecord>) -> serde_json::Value {
        serde_json::from_str(&file.render(tasks)).expect("the list renders as JSON")
    }

    #[test]
    fn the_list_sits_beside_the_state_file() {
        assert_eq!(
            TaskListFile::beside(Path::new("/run/mesh/alice.state.json")),
            Path::new("/run/mesh/alice.tasks.json"),
            "the default state file name loses its .state part"
        );
        assert_eq!(
            TaskListFile::beside(Path::new("/tmp/daemon.json")),
            Path::new("/tmp/daemon.tasks.json"),
            "a named state file keeps its stem"
        );
    }

    #[test]
    fn a_row_carries_what_a_status_line_draws() {
        let file = TaskListFile::new("unused.tasks.json".into());
        let mut tasks = HashMap::new();
        let mut working = record(
            TaskRole::Receiver,
            TaskState::Working,
            "count files",
            Instant::now(),
        );
        working.shown_progress = Some(50.try_into().expect("50 is a valid percentage"));
        tasks.insert(TaskId::random(), working);

        let list = list_of(&file, &tasks);
        let row = &list["tasks"][0];
        assert_eq!(row["direction"], "received", "the worker side is received");
        assert_eq!(row["state"], "working", "the state is the friendly name");
        assert_eq!(row["label"], "count files", "the label is the brief's");
        assert_eq!(row["progress"], 50, "the shown progress is a percentage");
        assert_eq!(row["review"], false, "no artifact waits for review");
        assert!(
            row["updated"].as_u64().is_some(),
            "updated is in unix seconds"
        );
    }

    #[test]
    fn the_list_keeps_the_newest_rows_up_to_the_cap() {
        let file = TaskListFile::new("unused.tasks.json".into());
        let start = Instant::now();
        let mut tasks = HashMap::new();
        let total = TASK_LIST_CAP * 10;
        for index in 0..total {
            let at = start + Duration::from_secs(u64::try_from(index).expect("small index"));
            tasks.insert(
                TaskId::random(),
                record(
                    TaskRole::Initiator,
                    TaskState::Submitted,
                    &format!("task {index}"),
                    at,
                ),
            );
        }

        let list = list_of(&file, &tasks);
        let rows = list["tasks"].as_array().expect("tasks is an array");
        assert_eq!(rows.len(), TASK_LIST_CAP, "the list stops at the cap");
        assert_eq!(
            rows[0]["label"],
            format!("task {}", total - 1),
            "the newest task comes first"
        );
        assert_eq!(
            rows[TASK_LIST_CAP - 1]["label"],
            format!("task {}", total - TASK_LIST_CAP),
            "the oldest tasks past the cap are the ones left out"
        );
    }

    #[test]
    fn an_unchanged_list_is_not_written_again() {
        let dir = std::env::temp_dir().join(format!("agent-gossip-tasks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
        let path = dir.join("alice.tasks.json");
        let mut file = TaskListFile::new(path.clone());
        let mut tasks = HashMap::new();
        tasks.insert(
            TaskId::random(),
            record(
                TaskRole::Initiator,
                TaskState::Working,
                "first",
                Instant::now(),
            ),
        );

        file.refresh(&tasks);
        let first = std::fs::read_to_string(&path).expect("the first refresh writes the file");
        std::fs::remove_file(&path).expect("the test file is deletable");
        file.refresh(&tasks);
        assert!(!path.exists(), "the same list costs no second write");

        tasks.insert(
            TaskId::random(),
            record(
                TaskRole::Receiver,
                TaskState::Submitted,
                "second",
                Instant::now(),
            ),
        );
        file.refresh(&tasks);
        let second = std::fs::read_to_string(&path).expect("a changed list is written");
        assert_ne!(first, second, "the new task reaches the file");
        file.remove();
        assert!(!path.exists(), "a clean stop deletes the list");
        std::fs::remove_dir_all(&dir).expect("the test temp directory is writable");
    }
}
