use std::collections::HashMap;
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Instant;

use habilis_network::runtime::ForeignFile;
use habilis_network::runtime::state_file::check_own_file;
use serde::Serialize;

use crate::a2a::status_update_params::{Progress, clean_label};
use crate::a2a::task_record::{Review, TaskRecord, TaskRole};
use crate::a2a::{TaskId, Waiting};

/// The most tasks the file lists, newest first, ended ones included: the plugins draw their task
/// list from it and count the tasks of a session's work in it. Past this many the oldest rows are
/// left out.
pub(crate) const TASK_LIST_CAP: usize = 64;

/// A longer file is no list: a list of [`TASK_LIST_CAP`] rows is far below it.
const TASK_LIST_READ_BOUND: u64 = 1024 * 1024;

/// The endings of the names of task lists: after a nickname, and after each other name of a state file.
const LIST_ENDINGS: [&str; 2] = [".tasks.json", ".tasks"];

/// The `writer` field of a list. A run knows a list from a file of its user by it.
const WRITER: &str = "agent-gossip";

/// Who chose the state path of a list, which says what a run replaces and removes beside it.
#[derive(Clone, Copy)]
pub(crate) enum StatePathKind {
    /// The run derived it in the runtime folder of the mesh, where only runs put files: a task list there is one
    /// of a run.
    Derived,
    /// The caller gave it, in a folder that can hold files of its user: a list of a run names its writer.
    Named,
}

impl StatePathKind {
    /// `named` is the state path that the caller gave, `None` where the run derives it.
    pub(crate) fn of(named: Option<&Path>) -> Self {
        match named {
            Some(_) => Self::Named,
            None => Self::Derived,
        }
    }

    fn holds(self, document: &serde_json::Value) -> bool {
        let of_a_run = match self {
            Self::Derived => true,
            Self::Named => document["writer"] == WRITER,
        };
        of_a_run && document["tasks"].is_array()
    }
}

/// The task list of a daemon, kept for a status line beside the state file and named in it as
/// `tasks_file`. The engine writes the state file on its own schedule and takes the app's fields
/// only once, at start, so a list that changes with every leg lives in a file of its own, which
/// the app rewrites the moment the list changes.
pub(crate) struct TaskListFile {
    path: PathBuf,
    state_path: StatePathKind,
    /// The document last written, so an unchanged list costs no write. At most [`TASK_LIST_CAP`]
    /// rows of capped labels.
    written: Option<String>,
    /// A digest of the task table the file holds. The daemon refreshes on every loop turn, and
    /// most turns change no task: an equal digest skips the sort and the render.
    seen: Option<u64>,
    /// The `role` of this agent's own entry of the meta document: one text of at most
    /// `TASK_LABEL_MAX_CHARS` characters, replaced on each change. A header shows it, and
    /// `session` reads it here: the engine rewrites the state file from what it took at start.
    role: Option<String>,
    /// The rows of the last refresh. An ended task leaves the task table two minutes after it
    /// closes, but its row stays here until newer rows push it past [`TASK_LIST_CAP`]: a plugin
    /// draws the list from this file, and a finished task must still count as done.
    rows: Vec<Row>,
}

/// The `role` an agent put in its own entry of the meta document, cleaned as a task label: a text
/// for its header, which the daemon does not read into.
pub(crate) fn role_of_entry(entry: Option<&serde_json::Value>) -> Option<String> {
    clean_label(entry?.get("role")?.as_str()?)
}

#[derive(Serialize, Hash, Clone)]
struct Row {
    id: TaskId,
    peer: String,
    direction: Direction,
    label: Option<String>,
    state: &'static str,
    /// Whether an `input-required` task waits on the sender's review of an artifact rather than
    /// on an answer to a question. The plugins show the two differently.
    review: bool,
    /// Whether the initiator's alarm went off for this task and no leg of the worker came since.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    overdue: bool,
    /// Whom a working task waits on: `"user"` or `"initiator"` (parked). Absent when nobody.
    #[serde(skip_serializing_if = "Waiting::is_nobody")]
    waiting: Waiting,
    progress: Option<u8>,
    updated: i64,
    /// When the last leg came, on the monotonic clock: the order of the rows.
    #[serde(skip)]
    at: Instant,
    #[serde(skip)]
    ended: bool,
}

impl Row {
    fn of(id: &TaskId, record: &TaskRecord) -> Self {
        let phase = record.phase;
        let ended = phase.is_ended();
        let state = phase.state().friendly_name();
        let review = phase.review() == Review::Awaiting;
        Self {
            id: id.clone(),
            peer: record.peer.to_string(),
            direction: match record.role {
                TaskRole::Initiator => Direction::Sent,
                TaskRole::Receiver => Direction::Received,
            },
            label: record.label.clone(),
            state,
            review,
            overdue: !ended && record.overdue_alarms > 0,
            waiting: phase.waiting(),
            progress: record.shown_progress.map(Progress::percent),
            updated: record.last_skill_unix.as_secs(),
            at: record.last_skill_activity,
            ended,
        }
    }
}

#[derive(Serialize, Hash, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Sent,
    Received,
}

impl TaskListFile {
    pub(crate) fn new(path: PathBuf, state_path: StatePathKind) -> Self {
        Self {
            path,
            state_path,
            written: None,
            seen: None,
            role: None,
            rows: Vec::new(),
        }
    }

    /// Record the role, so the next refresh writes it when it changed.
    pub(crate) fn set_role(&mut self, role: Option<String>) {
        if self.role != role {
            self.role = role;
            self.seen = None;
        }
    }

    /// Where the list lives next to a state file: `<nick>.state.json` gives `<nick>.tasks.json`, and
    /// each other name `N` gives `N.tasks`. So 2 names never give 1 list, and a run cannot write
    /// over or remove the list of another run.
    pub(crate) fn beside(state_file: &Path) -> PathBuf {
        let [after_a_nick, after_a_name] = LIST_ENDINGS;
        let name = state_file.file_name().unwrap_or_default();
        let nick = name
            .to_str()
            .and_then(|name| name.strip_suffix(".state.json"));
        let list = if let Some(nick) = nick {
            OsString::from(format!("{nick}{after_a_nick}"))
        } else {
            let mut list = name.to_owned();
            list.push(after_a_name);
            list
        };
        state_file.with_file_name(list)
    }

    /// Refuses a state path with the name of a task list, so that no run takes the list of another run as its
    /// state file.
    pub(crate) fn check_state_name(state_file: &Path) -> anyhow::Result<()> {
        let name = state_file.file_name().unwrap_or_default();
        let name = name.as_encoded_bytes().to_ascii_lowercase();
        let is_a_list_name = LIST_ENDINGS
            .iter()
            .any(|ending| name.ends_with(ending.as_bytes()));
        anyhow::ensure!(
            !is_a_list_name,
            "{} has the name of a file that a run keeps beside a state file, and a start replaces only a file that \
             a run wrote: use another state file, or move this one away",
            state_file.display()
        );
        Ok(())
    }

    /// Refuses a file at `path` that no run made: a run writes over its task list and removes it.
    pub(crate) fn check(path: &Path, state_path: StatePathKind) -> Result<(), ForeignFile> {
        use std::io::Read as _;

        check_own_file(path, |file| {
            if file.metadata()?.len() > TASK_LIST_READ_BOUND {
                return Ok(false);
            }
            let mut bytes = Vec::new();
            file.take(TASK_LIST_READ_BOUND).read_to_end(&mut bytes)?;
            // A write of the list is not synced, so a power loss can leave zeros at its length.
            if bytes.iter().all(|byte| *byte == 0) {
                return Ok(true);
            }
            let document = serde_json::from_slice::<serde_json::Value>(&bytes);
            Ok(document.is_ok_and(|document| state_path.holds(&document)))
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Rewrites the file when the list differs from the one last written. A failed write is
    /// tried again on the next refresh, the digest left unmarked: a change after which no task
    /// moves again, such as the reap of the last task, would else stay out of the file. A stale
    /// status line must not stop the daemon.
    pub(crate) fn refresh(&mut self, tasks: &HashMap<TaskId, TaskRecord>) {
        let digest = Self::digest(tasks);
        if self.seen == Some(digest) {
            return;
        }
        self.rows = Self::rows(tasks, &self.rows);
        let document = self.document();
        if self.written.as_deref() != Some(document.as_str()) {
            // A file of the user that came to the path after the start stays. The digest is kept, so that no turn
            // reads that file again until the list changes.
            if Self::check(&self.path, self.state_path).is_err() {
                self.seen = Some(digest);
                return;
            }
            // Task labels are the user's words, so the file is private, as the state file is.
            if crate::private_file::write(&self.path, &document).is_err() {
                return;
            }
            self.written = Some(document);
        }
        self.seen = Some(digest);
    }

    /// Deletes the list on a clean stop, as the engine does the state file. A file of the user at the path stays.
    pub(crate) fn remove(&self) {
        if Self::check(&self.path, self.state_path).is_ok() {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// The list as the file holds it, from the last refresh.
    pub(crate) fn document(&self) -> String {
        match self.role.as_ref() {
            Some(role) => serde_json::json!({ "tasks": self.rows, "role": role, "writer": WRITER })
                .to_string(),
            None => serde_json::json!({ "tasks": self.rows, "writer": WRITER }).to_string(),
        }
    }

    /// The rows of the task table, and the ended rows of `before` whose task left it, newest
    /// first up to the cap.
    fn rows(tasks: &HashMap<TaskId, TaskRecord>, before: &[Row]) -> Vec<Row> {
        let forgotten = before
            .iter()
            .filter(|row| row.ended && !tasks.contains_key(&row.id));
        let live = tasks.iter().map(|(id, record)| Row::of(id, record));
        let mut rows: Vec<Row> = live.chain(forgotten.cloned()).collect();
        // Newest first, the id breaking a tie so the order never follows the map's.
        rows.sort_by(|left, right| {
            let newer = right.at.cmp(&left.at);
            newer.then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        rows.truncate(TASK_LIST_CAP);
        rows
    }

    /// A digest of every row, the same whatever the map's order. Hashed from [`Row::of`], so a
    /// field a row gains cannot be missed here.
    fn digest(tasks: &HashMap<TaskId, TaskRecord>) -> u64 {
        let rows = tasks.iter().map(|(id, record)| {
            let mut hasher = DefaultHasher::new();
            Row::of(id, record).hash(&mut hasher);
            hasher.finish()
        });
        rows.fold(tasks.len() as u64, u64::wrapping_add)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use habilis_network::protocol::{Identity, Nickname};

    use super::{StatePathKind, TASK_LIST_CAP, TASK_LIST_READ_BOUND, TaskListFile, role_of_entry};
    use crate::a2a::task_phase::{TaskPhase, WorkWait};
    use crate::a2a::task_record::{TaskRecord, TaskRole};
    use crate::a2a::{TaskId, TaskState, Waiting};

    #[test]
    fn a_list_of_zeros_is_a_list_that_a_run_wrote() {
        let path = std::env::temp_dir().join(format!("ag-list-zeros-{}", std::process::id()));
        std::fs::write(&path, [0_u8; 64]).expect("writable");
        let checked = TaskListFile::check(&path, StatePathKind::Named);
        let too_long = usize::try_from(TASK_LIST_READ_BOUND + 1).expect("a small bound");
        std::fs::write(&path, vec![0_u8; too_long]).expect("writable");
        let longer_than_a_list = TaskListFile::check(&path, StatePathKind::Named);
        let _ = std::fs::remove_file(&path);
        assert!(longer_than_a_list.is_err(), "a longer file is no list");
        assert!(
            checked.is_ok(),
            "a write of the list is not synced: {checked:?}"
        );
    }

    #[test]
    fn a_file_that_holds_no_task_array_is_no_list() {
        let path = std::env::temp_dir().join(format!("ag-list-none-{}", std::process::id()));
        std::fs::write(&path, r#"{"name":"mine","writer":"agent-gossip"}"#).expect("writable");
        let at_derived = TaskListFile::check(&path, StatePathKind::Derived);
        let at_named = TaskListFile::check(&path, StatePathKind::Named);
        let _ = std::fs::remove_file(&path);
        assert!(at_derived.is_err(), "a run takes only a list of tasks");
        assert!(at_named.is_err(), "the writer alone makes no list");
    }

    #[test]
    fn a_refused_write_waits_for_the_next_change_of_the_list() {
        let path = std::env::temp_dir().join(format!("ag-list-refused-{}", std::process::id()));
        std::fs::write(&path, r#"{"name":"mine"}"#).expect("writable");
        let mut file = TaskListFile::new(path.clone(), StatePathKind::Named);
        let tasks = HashMap::new();
        file.refresh(&tasks);
        std::fs::remove_file(&path).expect("the file of the user goes");

        file.refresh(&tasks);
        let written_with_no_change = path.exists();
        file.set_role(Some("reviewer".to_owned()));
        file.refresh(&tasks);
        let written_after_a_change = path.exists();
        let _ = std::fs::remove_file(&path);

        assert!(
            !written_with_no_change,
            "else each turn of the loop reads a file of up to 1 MiB"
        );
        assert!(
            written_after_a_change,
            "the path is free now, and the role is news for the reader"
        );
    }

    fn record(role: TaskRole, state: TaskState, label: &str, at: Instant) -> TaskRecord {
        let peer = (
            Identity::generate().author_key(),
            Nickname::from("calm-otter"),
        );
        let mut record = TaskRecord::open(peer, role, TaskPhase::of_state(state), at);
        record.label = Some(label.to_owned());
        record
    }

    fn list_of(tasks: &HashMap<TaskId, TaskRecord>) -> serde_json::Value {
        let mut file = TaskListFile::new(PathBuf::new(), StatePathKind::Derived);
        file.rows = TaskListFile::rows(tasks, &file.rows);
        serde_json::from_str(&file.document()).expect("the list renders as JSON")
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
            Path::new("/tmp/daemon.json.tasks"),
            "each other name keeps the whole of itself"
        );
    }

    #[test]
    fn no_two_state_file_names_share_a_list() {
        let utf8 = [
            "alice.state.json",
            "alice.json",
            "alice",
            "alice.tasks",
            "alice.tasks.json",
            "alice.state",
            "alice.state.json.tasks",
            "alice.state.json.state.json",
            ".state.json",
            ".json",
        ];
        // 2 names that differ only in bytes that are no UTF-8.
        let names = utf8.iter().map(OsStr::new).chain([
            OsStr::from_bytes(b"\xfe.json"),
            OsStr::from_bytes(b"\xff.json"),
        ]);
        let mut lists = BTreeMap::new();
        for name in names {
            let list = TaskListFile::beside(&Path::new("/run/mesh").join(name));
            if let Some(other) = lists.insert(list.clone(), name) {
                panic!("{other:?} and {name:?} share the list {list:?}");
            }
        }
    }

    #[test]
    fn only_a_text_with_something_to_show_is_a_role() {
        for entry in [
            serde_json::json!({ "role": "" }),
            serde_json::json!({ "role": 7 }),
            serde_json::json!({ "role": null }),
            serde_json::json!({ "model": "x", "host": "y" }),
        ] {
            assert_eq!(
                role_of_entry(Some(&entry)),
                None,
                "a header must stay bare for {entry}"
            );
        }
    }

    #[test]
    fn a_row_carries_what_a_status_line_draws() {
        let mut tasks = HashMap::new();
        let mut working = record(
            TaskRole::Receiver,
            TaskState::Working,
            "count files",
            Instant::now(),
        );
        working.shown_progress = Some(50.try_into().expect("50 is a valid percentage"));
        tasks.insert(TaskId::random(), working);

        let list = list_of(&tasks);
        let row = &list["tasks"][0];
        assert_eq!(row["direction"], "received", "the worker side is received");
        assert_eq!(row["state"], "working", "the state is the friendly name");
        assert_eq!(row["label"], "count files", "the label is the brief's");
        assert_eq!(row["progress"], 50, "the shown progress is a percentage");
        assert_eq!(row["review"], false, "no artifact waits for review");
        assert!(
            row.get("waiting").is_none(),
            "a task that waits on nobody leaves the key out"
        );
        assert!(
            row["updated"].as_u64().is_some(),
            "updated is in unix seconds"
        );
    }

    #[test]
    fn a_row_names_whom_a_working_task_waits_on() {
        for (waiting, word) in [(Waiting::Initiator, "initiator"), (Waiting::User, "user")] {
            let mut tasks = HashMap::new();
            let mut parked = record(
                TaskRole::Initiator,
                TaskState::Working,
                "port it",
                Instant::now(),
            );
            parked.phase = match waiting {
                Waiting::User => TaskPhase::Working(WorkWait::OnUser),
                Waiting::Nobody | Waiting::Initiator => TaskPhase::Parked,
            };
            tasks.insert(TaskId::random(), parked);
            let list = list_of(&tasks);
            assert_eq!(
                list["tasks"][0]["waiting"], word,
                "a status line tells a parked task, and one on its user, from one at work"
            );
        }
    }

    #[test]
    fn a_row_says_when_the_initiator_s_alarm_went_off() {
        let mut tasks = HashMap::new();
        let mut late = record(
            TaskRole::Initiator,
            TaskState::Working,
            "slow",
            Instant::now(),
        );
        late.overdue_alarms = 1;
        tasks.insert(TaskId::random(), late);
        assert_eq!(
            list_of(&tasks)["tasks"][0]["overdue"],
            true,
            "a plugin shows an overdue task apart"
        );
    }

    /// A plugin draws its task list from the file: a finished task must stay done in it after
    /// the task table reaps the record, and a task dropped while open must leave it.
    #[test]
    fn an_ended_row_outlives_its_record_and_an_open_one_does_not() {
        let mut file = TaskListFile::new(PathBuf::new(), StatePathKind::Derived);
        let now = Instant::now();
        let done = TaskId::random();
        let mut tasks = HashMap::new();
        tasks.insert(
            done.clone(),
            record(TaskRole::Receiver, TaskState::Completed, "done", now),
        );
        tasks.insert(
            TaskId::random(),
            record(TaskRole::Initiator, TaskState::Submitted, "dropped", now),
        );
        file.rows = TaskListFile::rows(&tasks, &file.rows);
        tasks.clear();
        file.rows = TaskListFile::rows(&tasks, &file.rows);

        let list: serde_json::Value =
            serde_json::from_str(&file.document()).expect("the list renders as JSON");
        let rows = list["tasks"].as_array().expect("tasks is an array");
        assert_eq!(rows.len(), 1, "only the ended row stays");
        assert_eq!(
            rows[0]["id"],
            done.as_str(),
            "the reaped task is still done"
        );
        assert_eq!(rows[0]["state"], "completed", "the row keeps its end");
    }

    #[test]
    fn the_list_keeps_the_newest_rows_up_to_the_cap() {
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

        let list = list_of(&tasks);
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
        let mut file = TaskListFile::new(path.clone(), StatePathKind::Derived);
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

    #[test]
    fn a_new_role_alone_writes_the_file_again() {
        let dir =
            std::env::temp_dir().join(format!("agent-gossip-tasks-role-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
        let path = dir.join("alice.tasks.json");
        let mut file = TaskListFile::new(path.clone(), StatePathKind::Derived);
        let tasks = HashMap::new();
        file.set_role(Some("reviewer".to_owned()));
        file.refresh(&tasks);

        file.set_role(Some("release captain".to_owned()));
        file.refresh(&tasks);

        let written = std::fs::read_to_string(&path)
            .expect("the daemon reads nothing back, so the list must be on disk");
        assert_eq!(
            written, r#"{"role":"release captain","tasks":[],"writer":"agent-gossip"}"#,
            "a new role changes no task, so the role alone must reach the file"
        );
        std::fs::remove_dir_all(&dir).expect("the test temp directory is removable");
    }

    /// The monotonic clock stops while the machine sleeps, so an `Instant` of an hour ago on that
    /// clock can be a day ago on the wall. The row shows the wall clock the record stamped.
    #[test]
    fn updated_is_the_wall_clock_of_the_last_leg_whatever_the_monotonic_clock_says() {
        let hour_ago = Instant::now()
            .checked_sub(Duration::from_secs(3600))
            .expect("the test host has been up for an hour or the clock reaches that far");
        let mut tasks = HashMap::new();
        let opened = record(TaskRole::Initiator, TaskState::Working, "slept", hour_ago);
        let stamped = opened.last_skill_unix.as_secs();
        tasks.insert(TaskId::random(), opened);

        let list = list_of(&tasks);
        assert_eq!(
            list["tasks"][0]["updated"].as_i64(),
            Some(stamped),
            "updated must not be derived from the monotonic instant"
        );
    }

    /// A write that failed leaves the digest unmarked, so the next refresh writes the list even
    /// when no task moves again, as after the reap of the last task.
    #[test]
    fn a_failed_write_is_tried_again_without_a_new_change() {
        let dir =
            std::env::temp_dir().join(format!("agent-gossip-tasks-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
        let path = dir.join("alice.tasks.json");
        let mut file = TaskListFile::new(path.clone(), StatePathKind::Derived);
        let mut tasks = HashMap::new();
        tasks.insert(
            TaskId::random(),
            record(
                TaskRole::Initiator,
                TaskState::Working,
                "last",
                Instant::now(),
            ),
        );
        file.refresh(&tasks);
        assert!(path.exists(), "the first refresh writes the file");

        std::fs::remove_dir_all(&dir).expect("the test temp directory is removable");
        tasks.clear();
        file.refresh(&tasks);
        std::fs::create_dir_all(&dir).expect("the test temp directory is writable");
        file.refresh(&tasks);
        let written = std::fs::read_to_string(&path).expect("the retry writes the empty list");
        assert_eq!(
            written, r#"{"tasks":[],"writer":"agent-gossip"}"#,
            "the reaped task left the file"
        );
        std::fs::remove_dir_all(&dir).expect("the test temp directory is removable");
    }
}
