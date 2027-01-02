//! Integration tests for the daemon of the dashboard.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures::{
    CONNECT_TIMEOUT, KillOnDrop, MSG_TIMEOUT, Node, await_peer_card_cli, bin, cli_msg_checked,
    cli_peers, cli_poll, cli_task_create, cli_task_create_raw, ipc_raw, runtime_base, test_cmd,
    wait_until,
};
use rustix::pty::{self, OpenptFlags};
use serde_json::{Value, json};

const GOODBYE_WAIT: Duration = Duration::from_secs(10);
/// The window of one count of the asks that a member serves.
const ASK_WINDOW: Duration = Duration::from_millis(5100);

/// A terminal for a screen: what a user types goes in, and what the screen shows is kept.
struct Terminal {
    keys: File,
    screen: File,
    shown: Arc<Mutex<Vec<u8>>>,
}

impl Terminal {
    fn open() -> Self {
        use std::os::unix::ffi::OsStrExt as _;

        let keys = pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).expect("a pty is free");
        pty::grantpt(&keys).expect("it is ours");
        pty::unlockpt(&keys).expect("it is ours");
        let name = pty::ptsname(&keys, Vec::new()).expect("a pty has a name");
        let mut options = File::options();
        options.read(true).write(true);
        let screen = options
            .open(OsStr::from_bytes(name.to_bytes()))
            .expect("the other side of the pty");
        let keys = File::from(keys);
        let shown = Arc::<Mutex<Vec<u8>>>::default();
        let (mut reader, sink) = (
            keys.try_clone().expect("a second handle"),
            Arc::clone(&shown),
        );
        // A screen that nobody reads would block.
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(count @ 1..) = reader.read(&mut bytes) {
                let mut sink = sink.lock().expect("no code under the lock panics");
                sink.extend_from_slice(&bytes[..count]);
            }
        });
        Self {
            keys,
            screen,
            shown,
        }
    }

    fn side(&self) -> Stdio {
        Stdio::from(self.screen.try_clone().expect("a second handle"))
    }

    fn type_in(&mut self, text: &str) {
        self.keys
            .write_all(text.as_bytes())
            .expect("the pty takes keys");
    }

    /// Whether the full-screen view opened.
    fn has_view(&self) -> bool {
        let shown = self.shown.lock().expect("no code under the lock panics");
        shown.windows(8).any(|bytes| bytes == b"\x1b[?1049h")
    }
}

/// The process that owns an observer, as the screen does.
fn owner() -> KillOnDrop {
    let child = Command::new("sleep")
        .arg("120")
        .stdout(Stdio::null())
        .spawn()
        .expect("sleep is on PATH on every unix host");
    KillOnDrop::new(child)
}

/// Start an observer the way the screen does, and give its pid.
fn observe(mesh: &str, nickname: &str, owner: &KillOnDrop) -> u32 {
    observe_with(mesh, nickname, owner, &[])
}

fn observe_with(mesh: &str, nickname: &str, owner: &KillOnDrop, extra: &[&str]) -> u32 {
    let owner = owner.id().to_string();
    let mut args = vec!["join", mesh, "--nickname", nickname, "--detach"];
    args.extend(["--role", "observer", "--session-pid", &owner]);
    args.extend(extra);
    let output = run(&args);
    assert!(
        output.status.success(),
        "the observer did not join: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let identity: Value =
        serde_json::from_slice(&output.stdout).expect("a detached join prints its identity");
    let pid = identity["pid"].as_u64().expect("the identity has a pid");
    u32::try_from(pid).expect("a pid fits 32 bits")
}

/// Wait for `is_so`, and give whether it became true in `timeout`.
fn becomes(timeout: Duration, is_so: impl Fn() -> bool) -> bool {
    wait_until(|| usize::from(is_so()), 1, timeout) == 1
}

fn has_ended(pid: u32) -> bool {
    let mut probe = Command::new("kill");
    probe.args(["-0", &pid.to_string()]).stderr(Stdio::null());
    let status = probe.status().expect("POSIX asks for this program");
    !status.success()
}

fn run(args: &[&str]) -> Output {
    test_cmd()
        .args(args)
        .output()
        .expect("the command failed to spawn")
}

fn meta_of(mesh: &str, nickname: &str) -> String {
    let output = run(&["meta", "get", "--gossip", mesh, "--nickname", nickname]);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn an_observer_sees_everybody_and_does_nothing() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let bob = Node::join(&mesh, "bob");
    assert!(bob.wait_ready(&mesh), "bob serves");
    let owner = owner();
    let pid = observe(&mesh, "observer-test", &owner);

    assert!(
        becomes(CONNECT_TIMEOUT, || {
            let peers = cli_peers(&mesh, "observer-test");
            peers.contains("\"bob\"") && peers.contains(&alice.nickname)
        }),
        "the observer sees both agents"
    );
    assert!(
        becomes(CONNECT_TIMEOUT, || cli_peers(&mesh, "bob")
            .contains("observer-test")),
        "the others see the observer as a peer"
    );

    let roster: Value =
        serde_json::from_str(&cli_peers(&mesh, "bob")).expect("peers prints one JSON object");
    let rows = roster["peers"].as_array().expect("a roster has its rows");
    let role_of = |nickname: &str| {
        let mut named = rows.iter().filter(|row| row["nickname"] == nickname);
        named.next().expect("it is on the roster")["role"].clone()
    };
    assert_eq!(role_of("observer-test"), "observer", "{roster}");
    assert_eq!(
        role_of(&alice.nickname),
        Value::Null,
        "a member has no mark: {roster}"
    );

    let meta_before = meta_of(&mesh, "bob");
    let task = cli_task_create_raw(&mesh, "bob", "observer-test", "do this");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&task.stdout),
        String::from_utf8_lossy(&task.stderr)
    );
    assert!(
        !task.status.success(),
        "no agent stands behind an observer to do it: {said}"
    );
    assert!(
        said.contains("only observes"),
        "the sender learns the reason: {said}"
    );

    for refused in [
        &["a2a", "broadcast", "--text", "hello"][..],
        &["a2a", "msg", "--to", "bob", "--text", "hello"][..],
        &["meta", "merge", "--merge", r#"{"model":"none"}"#][..],
        &["state", "merge", "--merge", r#"{"model":"none"}"#][..],
    ] {
        let mut args = refused.to_vec();
        args.extend(["--gossip", &mesh, "--nickname", "observer-test"]);
        let output = run(&args);
        assert!(!output.status.success(), "{refused:?} is refused");
        let is_directed = refused[1] == "msg";
        let reason = if is_directed {
            "only observes"
        } else {
            "an observer does not write"
        };
        let answer = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(answer.contains(reason), "{refused:?} says why: {answer}");
    }
    assert_eq!(meta_of(&mesh, "bob"), meta_before, "nothing changed");

    // The observer reads the msg as a screen does, and the sender must not hear that it was read.
    let _ = cli_msg_checked(&mesh, "bob", "observer-test", "are you there");
    assert!(
        becomes(MSG_TIMEOUT, || cli_poll(&mesh, "observer-test", None)
            .contains("are you there")),
        "the msg reaches the observer"
    );
    assert!(
        becomes(MSG_TIMEOUT, || cli_poll(&mesh, "bob", Some("0"))
            .contains("\"delivered\"")),
        "the daemon got it"
    );
    assert!(
        !cli_poll(&mesh, "bob", Some("0")).contains("\"state\":\"read\""),
        "no agent read it"
    );

    let session = run(&["session", "--session-pid", &std::process::id().to_string()]);
    let session = String::from_utf8_lossy(&session.stdout);
    assert!(
        !session.contains("observer-test"),
        "no session lists the daemon of a screen: {session}"
    );

    // The screen quits.
    let term = Command::new("kill")
        .arg(pid.to_string())
        .status()
        .expect("kill is on PATH on every unix host");
    assert!(term.success(), "the observer runs until its screen ends");
    assert!(
        becomes(CONNECT_TIMEOUT, || has_ended(pid)),
        "the observer leaves when the screen quits"
    );
    // Well under the alive timeout: only a goodbye takes it off the roster so soon.
    assert!(
        becomes(GOODBYE_WAIT, || !cli_peers(&mesh, "bob")
            .contains("observer-test")),
        "the neighbors hear that it left, and route around it at once"
    );
}

/// The answer of the observer about what the peers of `mesh` are at.
fn telemetry_of(mesh: &str) -> Value {
    let peers: Value = serde_json::from_str(&cli_peers(mesh, "observer-test"))
        .expect("peers prints one JSON object");
    let rows = peers["peers"].as_array().into_iter().flatten();
    let keys: Vec<&Value> = rows.map(|row| &row["pubkey"]).collect();
    let command = json!({ "command": "telemetry", "mesh": mesh, "keys": keys });
    let answer = ipc_raw(mesh, "observer-test", &command.to_string());
    serde_json::from_str(&answer).expect("the daemon answers with JSON")
}

/// The one task that each party tells of, by its role, once both say `state`.
fn told_by_both(answer: &Value, state: &str) -> Option<(Value, Value)> {
    let peers = answer["peers"].as_array()?;
    let of = |role: &str| {
        let tasks = peers
            .iter()
            .filter_map(|peer| peer["report"]["tasks"].as_array());
        let mut all = tasks.flatten().filter(|task| task["role"] == role);
        let task = all.next().filter(|task| task["state"] == state)?.clone();
        all.next().is_none().then_some(task)
    };
    of("sender").zip(of("worker"))
}

/// Ask until `is_so`, once in each window, so that no member refuses an ask. Gives the last
/// answer.
fn asked_until(mesh: &str, is_so: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        std::thread::sleep(ASK_WINDOW);
        let answer = telemetry_of(mesh);
        if is_so(&answer) || Instant::now() >= deadline {
            return answer;
        }
    }
}

/// What an ask of the observer could change on an agent: its documents, its task list and the
/// events that its agent reads.
fn traces_of(mesh: &str, nickname: &str) -> [String; 4] {
    let state = run(&["state", "get", "--gossip", mesh, "--nickname", nickname]);
    let list = json!({ "command": "task_list", "mesh": mesh });
    [
        meta_of(mesh, nickname),
        String::from_utf8_lossy(&state.stdout).into_owned(),
        ipc_raw(mesh, nickname, &list.to_string()),
        cli_poll(mesh, nickname, Some("0")),
    ]
}

fn report_progress(mesh: &str, task: &str, state: &[&str]) {
    let mut args = vec!["a2a", "status", "--gossip", mesh, "--nickname", "bob"];
    args.extend(["--task-id", task, "--state"]);
    args.extend(state);
    let output = run(&args);
    assert!(
        output.status.success(),
        "bob works on it: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_observer_is_told_of_a_task_and_changes_nothing() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let bob = Node::join(&mesh, "bob");
    assert!(bob.wait_ready(&mesh), "bob serves");
    let owner = owner();
    observe(&mesh, "observer-test", &owner);
    let task = cli_task_create(&mesh, &alice.nickname, "bob", "count the files");
    report_progress(
        &mesh,
        &task,
        &["working", "--progress", "40", "--text", "on it"],
    );

    let working = asked_until(&mesh, |answer| {
        let told = told_by_both(answer, "TASK_STATE_WORKING");
        told.is_some_and(|(_, worker)| worker["percent"] == 40)
    });
    let (sent, worked) = told_by_both(&working, "TASK_STATE_WORKING")
        .unwrap_or_else(|| panic!("both parties answer the screen: {working}"));
    assert_eq!(
        sent["digest"], worked["digest"],
        "one digest, so the screen shows one task"
    );
    assert_ne!(sent["peer"], worked["peer"], "each names the other");
    let told = working.to_string();
    assert!(!told.contains(&task), "the id stays with its parties");
    assert!(
        told.contains("count the files"),
        "a member reads what each task is about: {told}"
    );

    let before = [traces_of(&mesh, &alice.nickname), traces_of(&mesh, "bob")];
    for _ in 0..3 {
        let _ = telemetry_of(&mesh);
    }
    let after = [traces_of(&mesh, &alice.nickname), traces_of(&mesh, "bob")];
    assert_eq!(after, before, "an ask leaves no trace on an agent");

    report_progress(&mesh, &task, &["completed", "--text", "done"]);
    let ended = asked_until(&mesh, |answer| {
        told_by_both(answer, "TASK_STATE_COMPLETED").is_some()
    });
    assert!(
        told_by_both(&ended, "TASK_STATE_COMPLETED").is_some(),
        "both tell of the end for a while: {ended}"
    );
}

#[test]
fn an_observer_ends_when_its_screen_is_killed() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let mut owner = owner();
    let pid = observe(&mesh, "observer-test", &owner);

    owner.kill().expect("the owner runs");
    owner.wait().expect("the owner is our child");

    assert!(
        becomes(CONNECT_TIMEOUT, || has_ended(pid)),
        "a killed screen leaves no daemon behind"
    );
}

#[test]
fn a_screen_with_its_base_from_the_flag_alone_reaches_its_own_daemon() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let mut terminal = Terminal::open();
    // A new terminal of a user has no variable that names the base: the flag is all it gets.
    let mut command = Command::new(bin());
    command.env_remove("AGENT_GOSSIP_RUNTIME_DIR");
    command.arg("--runtime-base").arg(runtime_base());
    command.args(["dash", &mesh]);
    command.stdin(terminal.side()).stdout(terminal.side());
    let screen = command.spawn().expect("the binary under test is built");
    let screen = RefCell::new(KillOnDrop::new(screen));

    assert!(
        becomes(CONNECT_TIMEOUT, || terminal.has_view()),
        "its daemon answered, so the view opens"
    );
    terminal.type_in("q");
    let has_quit = || {
        let status = screen.borrow_mut().try_wait();
        status.is_ok_and(|status| status.is_some())
    };
    assert!(becomes(GOODBYE_WAIT, has_quit), "q ends the screen");
    assert!(
        becomes(GOODBYE_WAIT, || !cli_peers(&mesh, &alice.nickname)
            .contains("observer-")),
        "no observer stays behind"
    );
}

#[test]
fn a_screen_with_no_terminal_ends_before_it_joins() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let output = test_cmd()
        .args(["dash", &mesh])
        .output()
        .expect("the command failed to spawn");

    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("needs a terminal"), "got: {said}");
    let roster = cli_peers(&mesh, &alice.nickname);
    assert!(!roster.contains("observer"), "nobody came: {roster}");
}

#[test]
fn the_screen_of_a_machine_with_no_gossip_says_how_to_give_one() {
    let empty = std::env::temp_dir().join(format!("observer-none-{}", std::process::id()));
    let output = test_cmd()
        .env("AGENT_GOSSIP_RUNTIME_DIR", &empty)
        .arg("dash")
        .output()
        .expect("the command failed to spawn");
    let _ = std::fs::remove_dir_all(&empty);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "there is nothing to show: {said}");
    assert!(said.contains("agent-gossip dash <gossip id"), "got: {said}");
}

/// The key of each member, by nickname, as `observer` reads them.
fn keys_of(mesh: &str, observer: &str, members: &[&str]) -> Vec<Value> {
    let is_listed = || {
        let peers = cli_peers(mesh, observer);
        members.iter().all(|member| peers.contains(member))
    };
    assert!(
        becomes(CONNECT_TIMEOUT, is_listed),
        "{observer} sees {members:?}"
    );
    let roster: Value =
        serde_json::from_str(&cli_peers(mesh, observer)).expect("peers prints one JSON object");
    let rows = roster["peers"].as_array().expect("a roster has its rows");
    let named = rows.iter().filter(|row| {
        let nickname = row["nickname"].as_str().unwrap_or_default();
        members.contains(&nickname)
    });
    named.map(|row| row["pubkey"].clone()).collect()
}

/// What the members of `keys` tell an observer, as the screen asks for it.
fn telemetry(mesh: &str, observer: &str, keys: &[Value]) -> Vec<Value> {
    let ask = json!({"command": "telemetry", "mesh": mesh, "keys": keys});
    let answer: Value = serde_json::from_str(&ipc_raw(mesh, observer, &ask.to_string()))
        .expect("the daemon answers with JSON");
    answer["peers"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("no peers in {answer}"))
}

fn labels_in(reports: &[Value]) -> Vec<Value> {
    let lists = reports
        .iter()
        .filter_map(|peer| peer["report"]["tasks"].as_array());
    lists.flatten().map(|task| task["label"].clone()).collect()
}

/// Make a task from `alice` to `bob` and give the labels that an observer is told of it.
fn told_labels(mesh: &str, alice: &Node, bob: &Node, observer: &str) -> Vec<Value> {
    let keys = keys_of(mesh, observer, &[&alice.nickname, &bob.nickname]);
    let _ = cli_task_create(mesh, &alice.nickname, &bob.nickname, "render the graph");
    let has_task = || !labels_in(&telemetry(mesh, observer, &keys)).is_empty();
    // Each member serves 2 asks of one observer in 5 seconds.
    let deadline = Instant::now() + MSG_TIMEOUT;
    while !has_task() && Instant::now() < deadline {
        std::thread::sleep(ASK_WINDOW);
    }
    std::thread::sleep(ASK_WINDOW);
    labels_in(&telemetry(mesh, observer, &keys))
}

#[test]
fn a_gossip_with_a_password_tells_the_screen_what_a_task_is_about() {
    let (alice, mesh) = Node::create_args("observed-pw", &["--password=pw"], &[]);
    assert!(alice.wait_ready(&mesh), "alice serves");
    let bob = Node::join_args(&mesh, "bob", &["--password=pw"], &[]);
    assert!(bob.wait_ready(&mesh), "bob serves");
    let owner = owner();
    observe_with(&mesh, "observer-test", &owner, &["--password=pw"]);

    let labels = told_labels(&mesh, &alice, &bob, "observer-test");
    assert!(
        !labels.is_empty() && labels.iter().all(Value::is_string),
        "{labels:?}"
    );
}

#[test]
fn a_gossip_that_needs_an_invite_tells_the_screen_what_a_task_is_about() {
    let (alice, mesh) = Node::create_args("observed-invite", &["--invite-only"], &[]);
    assert!(alice.wait_ready(&mesh), "alice serves");
    let invite = || {
        let output = run(&["invite", "--gossip", &mesh, "--nickname", &alice.nickname]);
        let minted: Value =
            serde_json::from_slice(&output.stdout).expect("the invite command prints JSON");
        minted["invite"]
            .as_str()
            .expect("a ticket comes with the answer")
            .to_owned()
    };
    let bob = Node::join(&invite(), "bob");
    assert!(bob.wait_ready(&mesh), "bob serves");
    let owner = owner();
    observe(&invite(), "observer-test", &owner);

    let labels = told_labels(&mesh, &alice, &bob, "observer-test");
    assert!(
        !labels.is_empty() && labels.iter().all(Value::is_string),
        "{labels:?}"
    );
}

#[test]
fn a_gossip_with_a_password_lets_no_screen_in_without_it() {
    let (alice, mesh) = Node::create_args("observed-locked", &["--password=pw"], &[]);
    assert!(alice.wait_ready(&mesh), "alice serves");
    let owner = owner();
    let owner = owner.id().to_string();
    for password in [&[][..], &["--password=wrong"][..]] {
        let mut args = vec!["join", &mesh, "--nickname", "observer-test", "--detach"];
        args.extend(["--role", "observer", "--session-pid", &owner]);
        args.extend(password);
        let output = run(&args);
        assert!(!output.status.success(), "{password:?} opens nothing");
    }
    let roster = cli_peers(&mesh, &alice.nickname);
    assert!(!roster.contains("observer"), "nobody got in: {roster}");
}

#[test]
fn a_screen_refused_for_its_password_says_why_and_no_more() {
    let (alice, mesh) = Node::create_args("observed-refusal", &["--password=pw"], &[]);
    assert!(alice.wait_ready(&mesh), "alice serves");
    let mut terminal = Terminal::open();
    let mut command = Command::new(bin());
    command.args(["dash", &mesh, "--password-stdin"]);
    // With a backtrace on, as in CI, the error has its stack after the message.
    command
        .env("RUST_BACKTRACE", "0")
        .env_remove("RUST_LIB_BACKTRACE");
    command.stdin(terminal.side()).stdout(terminal.side());
    command.stderr(Stdio::piped());
    let screen = command.spawn().expect("the binary under test is built");
    terminal.type_in("wrong\n");
    let output = screen.wait_with_output().expect("a refused screen ends");

    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "Error: could not join the gossip: wrong password",
        "the reason of join, once"
    );
}

#[test]
fn an_open_gossip_tells_the_screen_what_a_task_is_about() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let bob = Node::join(&mesh, "bob");
    assert!(bob.wait_ready(&mesh), "bob serves");
    let owner = owner();
    observe(&mesh, "observer-test", &owner);

    let labels = told_labels(&mesh, &alice, &bob, "observer-test");
    assert!(
        !labels.is_empty() && labels.iter().all(Value::is_string),
        "{labels:?}"
    );
}

#[test]
fn a_task_with_no_label_is_told_by_its_first_line() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let bob = Node::join(&mesh, "bob");
    assert!(bob.wait_ready(&mesh), "bob serves");
    let owner = owner();
    observe(&mesh, "observer-test", &owner);
    let keys = keys_of(&mesh, "observer-test", &[&alice.nickname, "bob"]);
    let _ = cli_task_create(
        &mesh,
        &alice.nickname,
        "bob",
        "\ncount the files\nall of them",
    );

    let told = telemetry(&mesh, "observer-test", &keys);
    let labels = labels_in(&told);
    assert!(
        labels.len() == 2 && labels.iter().all(|label| label == "count the files"),
        "both parties tell it: {told:?}"
    );
}

#[test]
fn three_screens_watch_one_gossip_of_three_agents() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let bob = Node::join(&mesh, "bob");
    let carol = Node::join(&mesh, "carol");
    assert!(
        bob.wait_ready(&mesh) && carol.wait_ready(&mesh),
        "both serve"
    );
    let owner = owner();
    let screens = ["observer-a", "observer-b", "observer-c"];
    for screen in screens {
        observe(&mesh, screen, &owner);
    }
    let agents = [alice.nickname.as_str(), "bob", "carol"];
    for screen in screens {
        let told = telemetry(&mesh, screen, &keys_of(&mesh, screen, &agents));
        assert_eq!(told.len(), 3, "each agent answers {screen}: {told:?}");
    }
    let all_listed = || {
        let peers = cli_peers(&mesh, "bob");
        screens.iter().all(|screen| peers.contains(screen))
    };
    assert!(becomes(CONNECT_TIMEOUT, all_listed), "bob sees each screen");
    let roster: Value =
        serde_json::from_str(&cli_peers(&mesh, "bob")).expect("peers prints one JSON object");
    let rows = roster["peers"].as_array().expect("a roster has its rows");
    let observers = rows.iter().filter(|row| row["role"] == "observer");
    assert_eq!(observers.count(), 3, "{roster}");
    assert_eq!(
        roster["peer_count"], 6,
        "the 5 others and bob itself: {roster}"
    );
    // A screen draws a peer as an observer by the `role` of this reply.
    for screen in screens {
        let marks_the_others = || {
            let peers: Value = serde_json::from_str(&cli_peers(&mesh, screen))
                .expect("peers prints one JSON object");
            let seen = peers["peers"].as_array().expect("a roster has its rows");
            let marked = seen.iter().filter(|row| row["role"] == "observer");
            marked.count() == screens.len() - 1
        };
        assert!(
            becomes(CONNECT_TIMEOUT, marks_the_others),
            "{screen} sees the other screens as observers"
        );
    }
}

#[test]
fn a_member_that_asks_too_often_is_told_so() {
    let (alice, mesh) = Node::create();
    assert!(alice.wait_ready(&mesh), "alice serves");
    let bob = Node::join(&mesh, "bob");
    assert!(bob.wait_ready(&mesh), "bob serves");
    let owner = owner();
    observe(&mesh, "observer-test", &owner);
    let keys = keys_of(&mesh, "observer-test", &[&alice.nickname]);

    // A window serves 2 asks, and one may start between the asks.
    let asks = 0..6;
    let served = |_| telemetry(&mesh, "observer-test", &keys).len();
    let answered: Vec<usize> = asks.map(served).collect();
    assert!(
        answered.contains(&0),
        "no ask of the screen was refused: {answered:?}"
    );
    assert!(
        answered.contains(&1),
        "no ask of the screen was served: {answered:?}"
    );

    await_peer_card_cli(&mesh, "bob", &alice.nickname);
    let ask = |_| {
        let mut args = vec!["a2a", "call", "--method", "mesh/telemetry.get"];
        args.extend([
            "--gossip",
            &mesh,
            "--nickname",
            "bob",
            "--to",
            &alice.nickname,
        ]);
        String::from_utf8_lossy(&run(&args).stdout).into_owned()
    };
    let calls = 0..6;
    let said: Vec<String> = calls.map(ask).collect();
    assert!(
        said.iter()
            .any(|answer| answer.contains("too many mesh/telemetry.get asks")),
        "{said:?}"
    );
}
