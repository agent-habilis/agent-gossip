#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::fs::{self, DirBuilder};
use std::io::{BufRead as _, BufReader, Read as _};
use std::net::TcpListener;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures::{KillOnDrop, test_cmd};
use habilis_network::util::process;

/// Bytes that no run writes into any of its files.
const FOREIGN: &str = "keep me: a file that no run wrote\n";

/// The words of each refusal of a file.
const REFUSAL: &str = "a start replaces only a file";

/// The longest that a start takes to serve or to exit, and a daemon to end.
const LIMIT: Duration = Duration::from_secs(120);

/// A private folder of 1 test: a runtime base and the files beside the state path. Removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        // Under /tmp, as the fixtures do: a socket path must stay under the sun_path limit.
        let root = PathBuf::from(format!("/tmp/ag-sp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        for folder in ["r", "r2", "f"] {
            builder
                .create(root.join(folder))
                .expect("the folder is writable");
        }
        Self { root }
    }

    fn base(&self) -> PathBuf {
        self.root.join("r")
    }

    /// A second runtime base, which knows nothing of a daemon of the first: what a cleared temp folder leaves.
    fn other_base(&self) -> PathBuf {
        self.root.join("r2")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.join("f").join(name)
    }

    fn place(&self, name: &str, text: &str, mode: u32) -> PathBuf {
        let path = self.file(name);
        fs::write(&path, text).expect("the folder is writable");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("an own file");
        path
    }

    /// The names of the files beside the state path, sorted.
    fn files(&self) -> Vec<String> {
        let entries = fs::read_dir(self.root.join("f")).expect("the folder is readable");
        let file_names = entries.map(|entry| entry.expect("a readable entry").file_name());
        let mut names: Vec<String> = file_names
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// How a start ends: it serves, or it exits.
enum Start {
    Serves { daemon: KillOnDrop, gossip: String },
    Refused(String),
}

/// A command of the CLI with `args` in the runtime base `base`.
fn command(base: &Path, args: &[&str]) -> Command {
    let mut command = test_cmd();
    command.env("AGENT_GOSSIP_RUNTIME_DIR", base).args(args);
    command
}

/// The foreground daemon of `args` on the state file `state`, in the runtime base `base`.
fn start(base: &Path, args: &[&str], state: &Path) -> Start {
    let mut daemon_command = command(base, args);
    daemon_command
        .args(["--nickname", "alice", "--state-file"])
        .arg(state);
    spawned(daemon_command)
}

/// The foreground daemon of `args` on its default state file, in the runtime base `base`.
fn start_at_the_default_path(base: &Path, args: &[&str]) -> Start {
    let mut daemon_command = command(base, args);
    daemon_command.args(["--nickname", "alice"]);
    spawned(daemon_command)
}

fn spawned(mut daemon_command: Command) -> Start {
    daemon_command.stdin(Stdio::null());
    daemon_command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = daemon_command.spawn().expect("the binary spawns");
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let said = thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = sender.send(line);
        }
    });
    let daemon = KillOnDrop::new(child);
    loop {
        match lines.recv_timeout(LIMIT) {
            Ok(line) => {
                let event: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                if event["event"] == "ready" {
                    let gossip = event["gossip"].as_str().expect("the gossip id").to_owned();
                    return Start::Serves { daemon, gossip };
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                drop(daemon);
                return Start::Refused(said.join().expect("the reader ends with the pipe"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("the start neither serves nor exits"),
        }
    }
}

fn create(base: &Path, state: &Path) -> Start {
    start(
        base,
        &["create", "--name", "g", "--lookup", "loopback"],
        state,
    )
}

fn serving(start: Start) -> (KillOnDrop, String) {
    match start {
        Start::Serves { daemon, gossip } => (daemon, gossip),
        Start::Refused(said) => panic!("the start was refused: {said}"),
    }
}

fn ends(daemon: &mut KillOnDrop) {
    let end = Instant::now() + LIMIT;
    while daemon.try_wait().expect("an own child").is_none() {
        assert!(Instant::now() < end, "the daemon still runs");
        thread::sleep(Duration::from_millis(20));
    }
}

fn leave(base: &Path, gossip: &str, daemon: &mut KillOnDrop) {
    let left: Output = command(base, &["leave", gossip])
        .output()
        .expect("the binary spawns");
    let said = String::from_utf8_lossy(&left.stderr);
    assert!(
        left.status.success(),
        "the daemon did not take the quit: {said}"
    );
    ends(daemon);
}

/// A new mesh serves through `state`, and leaves.
fn after_a_start_and_a_leave(base: &Path, state: &Path) {
    let (mut daemon, gossip) = serving(create(base, state));
    leave(base, &gossip, &mut daemon);
}

/// The key of the member that serves through `state`.
fn member(base: &Path, state: &Path) -> String {
    let mut asked = command(base, &["ready", "--state-file"]);
    let ready: Output = asked.arg(state).output().expect("the binary spawns");
    let identity: serde_json::Value = serde_json::from_slice(&ready.stdout).unwrap_or_default();
    identity["member"]
        .as_str()
        .unwrap_or_else(|| panic!("no member: {}", String::from_utf8_lossy(&ready.stderr)))
        .to_owned()
}

fn held(path: &Path) -> Option<(Vec<u8>, u32)> {
    let mode = fs::symlink_metadata(path).ok()?.permissions().mode();
    Some((fs::read(path).ok()?, mode))
}

/// A start on `state` is refused and names `named`, and the file `foreign` keeps its bytes and its mode.
fn refused_and_untouched(scratch: &Scratch, state: &Path, foreign: &Path) {
    let before = held(foreign);
    match create(&scratch.base(), state) {
        Start::Serves {
            mut daemon, gossip, ..
        } => {
            leave(&scratch.base(), &gossip, &mut daemon);
            let after = held(foreign).map(|(bytes, _)| bytes.len());
            panic!(
                "the start took the path; {} had {} bytes, after a leave: {after:?}",
                foreign.display(),
                before.map_or(0, |(bytes, _)| bytes.len())
            );
        }
        Start::Refused(said) => {
            assert!(said.contains(REFUSAL), "the refusal says why: {said}");
            assert!(
                said.contains(&foreign.display().to_string()),
                "the refusal names the file: {said}"
            );
        }
    }
    let name = foreign.display();
    assert_eq!(
        held(foreign),
        before,
        "a refused start changes no byte and no mode: {name}"
    );
}

#[test]
fn a_start_writes_over_no_foreign_state_file() {
    let scratch = Scratch::new("state");
    let state = scratch.place("notes.txt", FOREIGN, 0o644);
    refused_and_untouched(&scratch, &state, &state);
}

#[test]
fn a_start_writes_over_no_foreign_key_file() {
    let scratch = Scratch::new("key");
    let foreign = scratch.place("server.key", FOREIGN, 0o600);
    refused_and_untouched(&scratch, &scratch.file("server.json"), &foreign);
}

#[test]
fn a_start_writes_over_no_foreign_key_file_of_the_length_of_a_key() {
    let scratch = Scratch::new("key40");
    let foreign = scratch.place("api.key", &"a".repeat(40), 0o600);
    refused_and_untouched(&scratch, &scratch.file("api.json"), &foreign);
}

#[test]
fn a_start_writes_over_no_foreign_run_file() {
    let scratch = Scratch::new("run");
    let foreign = scratch.place("job.run", FOREIGN, 0o644);
    refused_and_untouched(&scratch, &scratch.file("job.json"), &foreign);
}

#[test]
fn a_start_writes_over_no_foreign_key_lock() {
    let scratch = Scratch::new("lock");
    let foreign = scratch.place("db.key.lock", FOREIGN, 0o644);
    refused_and_untouched(&scratch, &scratch.file("db.json"), &foreign);
}

#[test]
fn a_start_writes_over_no_foreign_run_temp_file() {
    let scratch = Scratch::new("tmp");
    let foreign = scratch.place("q.run.tmp", FOREIGN, 0o644);
    refused_and_untouched(&scratch, &scratch.file("q.json"), &foreign);
}

#[test]
fn a_start_writes_over_no_foreign_run_lock() {
    let scratch = Scratch::new("run-lock");
    let foreign = scratch.place("l.run.lock", FOREIGN, 0o644);
    refused_and_untouched(&scratch, &scratch.file("l.json"), &foreign);
}

#[test]
fn a_start_writes_over_no_foreign_task_list() {
    let scratch = Scratch::new("tasks");
    // the 2 names of a list, and JSON that is no task list
    for (state, list, text) in [
        ("t.json", "t.json.tasks", FOREIGN),
        ("n.state.json", "n.tasks.json", FOREIGN),
        ("j.json", "j.json.tasks", r#"{"name":"mine"}"#),
        // a task list that no run wrote
        ("s.json", "s.json.tasks", r#"{"tasks":[]}"#),
        (
            "r.json",
            "r.json.tasks",
            r#"{"tasks":[],"writer":"another-tool"}"#,
        ),
    ] {
        let foreign = scratch.place(list, text, 0o644);
        refused_and_untouched(&scratch, &scratch.file(state), &foreign);
    }
}

/// The folder of the mesh in `base` that holds the default state file of `alice`.
fn mesh_folder(base: &Path) -> PathBuf {
    let entries = fs::read_dir(base).expect("the base is readable");
    let mut folders = entries.map(|entry| entry.expect("a readable entry").path());
    folders
        .find(|folder| folder.join("alice.state.json").exists())
        .expect("a default state file")
}

#[test]
fn a_start_with_no_state_file_writes_over_no_foreign_task_list() {
    let scratch = Scratch::new("default");
    let base = scratch.base();
    let (mut holder, gossip) = serving(create(&base, &scratch.file("holder.json")));
    leave(&base, &gossip, &mut holder);
    let topic = format!("state-path-{}", std::process::id());
    for args in [
        &["join", gossip.as_str()][..],
        &["topic", topic.as_str()][..],
    ] {
        let (mut first_run, mesh) = serving(start_at_the_default_path(&base, args));
        let list = mesh_folder(&base).join("alice.tasks.json");
        leave(&base, &mesh, &mut first_run);
        fs::write(&list, FOREIGN).expect("the folder of the mesh stays");
        match start_at_the_default_path(&base, args) {
            Start::Serves {
                mut daemon,
                gossip: taken,
                ..
            } => {
                leave(&base, &taken, &mut daemon);
                let after = fs::read_to_string(&list).ok();
                panic!("the start took the path; the list after a leave: {after:?}");
            }
            Start::Refused(said) => {
                assert!(said.contains(REFUSAL), "the refusal says why: {said}");
                let named = said.contains(&list.display().to_string());
                assert!(named, "the refusal names the file: {said}");
            }
        }
        let kept = fs::read_to_string(&list).expect("the file stays");
        assert_eq!(kept, FOREIGN, "a refused start changes no byte");
        fs::remove_file(&list).expect("an own file");
    }
}

/// The task list at `list`, once a run wrote it.
fn list_of_a_run(list: &Path) -> serde_json::Value {
    let end = Instant::now() + LIMIT;
    loop {
        let text = fs::read_to_string(list).unwrap_or_default();
        if let Ok(document) = serde_json::from_str(&text) {
            return document;
        }
        assert!(Instant::now() < end, "the run writes its list");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Puts `role` into the meta entry of alice. The run writes its list before the merge answers.
fn takes_a_role(base: &Path, gossip: &str, role: &str) {
    let entry = serde_json::json!({ "role": role }).to_string();
    let words = ["meta", "merge", "--gossip", gossip, "--nickname", "alice"];
    let merged = command(base, &words)
        .args(["--merge", &entry])
        .output()
        .expect("the binary spawns");
    let said = String::from_utf8_lossy(&merged.stderr);
    assert!(merged.status.success(), "the merge failed: {said}");
}

#[test]
fn a_named_path_in_the_runtime_folder_takes_no_list_by_its_place() {
    let scratch = Scratch::new("by-place");
    let base = scratch.base();
    let (mut holder, gossip) = serving(create(&base, &scratch.file("holder.json")));
    leave(&base, &gossip, &mut holder);
    let join = ["join", gossip.as_str()];
    let (mut first_run, mesh) = serving(start_at_the_default_path(&base, &join));
    let folder = mesh_folder(&base);
    let list = folder.join("alice.tasks.json");
    leave(&base, &mesh, &mut first_run);
    // the list of a release that names no writer in it
    let unnamed = r#"{"tasks":[]}"#;

    // at the path that the run derives, only runs put files
    fs::write(&list, unnamed).expect("the folder of the mesh stays");
    let (mut derived, served) = serving(start_at_the_default_path(&base, &join));
    leave(&base, &served, &mut derived);

    // the same path, given by the caller
    fs::write(&list, unnamed).expect("the folder of the mesh stays");
    match start(&base, &join, &folder.join("alice.state.json")) {
        Start::Serves {
            mut daemon,
            gossip: taken,
        } => {
            leave(&base, &taken, &mut daemon);
            panic!("the start took a list that names no writer");
        }
        Start::Refused(said) => {
            let names_it = said.contains(&list.display().to_string());
            assert!(names_it, "the refusal names the file: {said}");
            assert!(
                said.contains("use another state file, or move this one away"),
                "a user of an earlier release learns what to do: {said}"
            );
        }
    }
    let kept = fs::read_to_string(&list).expect("the file stays");
    assert_eq!(kept, unnamed, "a refused start changes no byte");
}

#[test]
fn a_run_writes_over_and_removes_no_file_that_came_to_its_list_path() {
    let scratch = Scratch::new("during");
    let (base, state) = (scratch.base(), scratch.file("s.json"));
    let list = scratch.file("s.json.tasks");
    let (mut daemon, gossip) = serving(create(&base, &state));
    list_of_a_run(&list);
    let foreign = r#"{"tasks":[]}"#;
    fs::write(&list, foreign).expect("an own file");

    takes_a_role(&base, &gossip, "reviewer");

    let kept = fs::read_to_string(&list).expect("the file stays");
    assert_eq!(
        kept, foreign,
        "a write of the list replaces no foreign file"
    );
    leave(&base, &gossip, &mut daemon);
    let after = fs::read_to_string(&list).expect("a clean stop removes no foreign file");
    assert_eq!(after, foreign, "a clean stop changes no foreign file");
}

#[test]
fn a_start_takes_the_list_of_a_killed_run_whose_state_file_is_gone() {
    let scratch = Scratch::new("no-snapshot");
    let (state, list) = (scratch.file("s.json"), scratch.file("s.json.tasks"));
    let (daemon, gossip) = serving(create(&scratch.base(), &state));
    list_of_a_run(&list);
    drop(daemon);
    fs::remove_file(&state).expect("a killed daemon leaves its snapshot");
    // a base that no longer knows the daemon, so that no sweep takes its files first
    let other = scratch.other_base();

    let (mut rejoined, gossip) = serving(start(&other, &["join", &gossip], &state));
    takes_a_role(&other, &gossip, "reviewer");

    let written = list_of_a_run(&list);
    assert_eq!(
        written["role"], "reviewer",
        "the list of the killed run is this run's now"
    );
    leave(&other, &gossip, &mut rejoined);
    assert!(!list.exists(), "a clean stop leaves no words of the user");
}

/// The start on `state` is refused and names `named`.
fn refused_naming(base: &Path, state: &Path, named: &Path) {
    match create(base, state) {
        Start::Serves {
            mut daemon, gossip, ..
        } => {
            leave(base, &gossip, &mut daemon);
            panic!("the start took {} beside the run", state.display());
        }
        Start::Refused(said) => {
            assert!(said.contains(REFUSAL), "the refusal says why: {said}");
            let names_it = said.contains(&named.display().to_string());
            assert!(names_it, "the refusal names the file: {said}");
        }
    }
}

#[test]
fn a_start_takes_no_file_that_another_run_uses_as_its_list_or_state_file() {
    let scratch = Scratch::new("shared");
    let base = scratch.base();
    let (state, list) = (scratch.file("t.json"), scratch.file("t.json.tasks"));

    // a copy of the state file of another run is at the list path of the next one
    let other = scratch.file("s.json");
    let (mut holder, gossip) = serving(create(&base, &other));
    fs::copy(&other, &list).expect("a snapshot at the list path");
    refused_naming(&base, &state, &list);
    let kept = fs::read_to_string(&list).expect("the copy stays");
    assert!(kept.contains("\"ready\""), "still a snapshot: {kept}");
    leave(&base, &gossip, &mut holder);
    fs::remove_file(&list).expect("the copy");

    // the list of a run is at the state path of the next one
    let (mut list_holder, list_gossip) = serving(create(&base, &state));
    let end = Instant::now() + LIMIT;
    while !list.exists() {
        assert!(Instant::now() < end, "the run writes its list");
        thread::sleep(Duration::from_millis(20));
    }
    refused_naming(&base, &list, &list);
    let kept_list = fs::read_to_string(&list).expect("the list of the holder stays");
    assert!(kept_list.contains("\"tasks\""), "still a list: {kept_list}");
    leave(&base, &list_gossip, &mut list_holder);
}

#[test]
fn a_start_writes_through_no_link_at_the_state_path() {
    let scratch = Scratch::new("link");
    let target = scratch.place("target.txt", FOREIGN, 0o644);
    let link = scratch.file("link.json");
    symlink(&target, &link).expect("the folder is writable");
    match create(&scratch.base(), &link) {
        Start::Serves {
            mut daemon, gossip, ..
        } => {
            leave(&scratch.base(), &gossip, &mut daemon);
            panic!("the start took the link as its state file");
        }
        Start::Refused(said) => {
            assert!(said.contains(REFUSAL), "the refusal says why: {said}");
            assert!(
                said.contains(&link.display().to_string()),
                "the refusal names the link: {said}"
            );
        }
    }
    let kept = fs::read_to_string(&target).expect("the target is there");
    assert_eq!(kept, FOREIGN, "nothing is written through the link");
    assert!(
        fs::symlink_metadata(&link).is_ok_and(|meta| meta.file_type().is_symlink()),
        "the link stays"
    );
}

#[test]
fn a_start_refuses_a_state_path_that_a_run_uses_for_another_file() {
    let beside_the_engine = ["x.key", "x.run", "x.key.lock", "x.run.lock", "x.run.tmp"];
    // the names of a task list, which a file system that takes no note of case holds as 1 file
    let beside_the_app = ["x.tasks", "x.tasks.json", "x.TASKS"];
    for name in beside_the_engine.into_iter().chain(beside_the_app) {
        let scratch = Scratch::new("own-name");
        match create(&scratch.base(), &scratch.file(name)) {
            Start::Serves {
                mut daemon, gossip, ..
            } => {
                leave(&scratch.base(), &gossip, &mut daemon);
                panic!("the start took {name} as its state file");
            }
            Start::Refused(said) => {
                assert!(said.contains(REFUSAL), "the refusal says why: {said}");
            }
        }
        assert_eq!(scratch.files(), Vec::<String>::new(), "{name}");
    }
}

/// The start fails on its local port before the engine sees the path, and the record of the failure is the one write.
#[test]
fn the_record_of_a_failed_start_writes_over_no_foreign_file() {
    let scratch = Scratch::new("record");
    let state = scratch.place("notes.txt", FOREIGN, 0o644);
    let busy = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = busy.local_addr().expect("a bound socket").port();
    let serve = format!("--a2a-serve={port}");
    let before = held(&state);

    let outcome = start(
        &scratch.base(),
        &["create", "--name", "g", "--lookup", "loopback", &serve],
        &state,
    );

    assert!(matches!(outcome, Start::Refused(_)), "the port is taken");
    assert_eq!(
        held(&state),
        before,
        "the file keeps its bytes and its mode"
    );
}

#[test]
fn a_start_takes_the_paths_that_its_own_runs_leave() {
    let scratch = Scratch::new("own");
    let (base, state) = (scratch.base(), scratch.file("s.json"));

    // a first start, on an absent path, and a quit: the key stays
    let (mut first_run, gossip) = serving(create(&base, &state));
    let first = member(&base, &state);
    process::terminate(first_run.id()).expect("an own child");
    ends(&mut first_run);

    // a kill: the snapshot stays too, in a base that no longer knows the daemon
    let (killed, _) = serving(start(&base, &["join", &gossip], &state));
    assert_eq!(member(&base, &state), first, "after a quit");
    drop(killed);
    assert!(state.exists(), "a killed daemon leaves its snapshot");
    let other = scratch.other_base();
    let (mut rejoined, _) = serving(start(&other, &["join", &gossip], &state));
    assert_eq!(member(&other, &state), first, "after a kill");

    // a leave takes the files, and the path is free again
    leave(&other, &gossip, &mut rejoined);
    after_a_start_and_a_leave(&base, &state);

    // an empty file, as `mktemp` makes it
    after_a_start_and_a_leave(&base, &scratch.place("empty.json", "", 0o600));

    // the record of a failed start
    let failed = scratch.file("failed.json");
    let busy = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = busy.local_addr().expect("a bound socket").port();
    let serve = format!("--a2a-serve={port}");
    let outcome = start(
        &base,
        &["create", "--name", "g", "--lookup", "loopback", &serve],
        &failed,
    );
    assert!(matches!(outcome, Start::Refused(_)), "the port is taken");
    assert!(failed.exists(), "the failure is on record");
    after_a_start_and_a_leave(&base, &failed);
}
