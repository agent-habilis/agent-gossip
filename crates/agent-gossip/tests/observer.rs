//! Integration tests for the daemon of the topology screen.

use std::process::{Command, Output, Stdio};
use std::time::Duration;

use agent_gossip_test_fixtures::{
    CONNECT_TIMEOUT, KillOnDrop, MSG_TIMEOUT, Node, cli_msg_checked, cli_peers, cli_poll,
    cli_task_create, cli_task_create_raw, ipc_raw, test_cmd, wait_until,
};
use serde_json::{Value, json};

const GOODBYE_WAIT: Duration = Duration::from_secs(10);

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
    let owner = owner.id().to_string();
    let output = test_cmd()
        .args(["join", mesh, "--nickname", nickname, "--detach"])
        .args(["--role", "observer", "--session-pid", &owner])
        .output()
        .expect("join command failed to spawn");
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
fn told_by_both(mesh: &str, state: &str) -> Option<(Value, Value)> {
    let answer = telemetry_of(mesh);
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

    assert!(
        becomes(CONNECT_TIMEOUT, || told_by_both(
            &mesh,
            "TASK_STATE_WORKING"
        )
        .is_some_and(|(_, worker)| worker["percent"] == 40)),
        "both parties answer the screen: {}",
        telemetry_of(&mesh)
    );
    let (sent, worked) = told_by_both(&mesh, "TASK_STATE_WORKING").expect("they just did");
    assert_eq!(
        sent["digest"], worked["digest"],
        "one digest, so the screen shows one task"
    );
    assert_ne!(sent["peer"], worked["peer"], "each names the other");
    let answer = telemetry_of(&mesh).to_string();
    assert!(!answer.contains(&task), "the id stays with its parties");
    assert!(
        !answer.contains("count the files"),
        "anyone can join this gossip, so it hears no label: {answer}"
    );

    let before = [traces_of(&mesh, &alice.nickname), traces_of(&mesh, "bob")];
    for _ in 0..3 {
        let _ = telemetry_of(&mesh);
    }
    let after = [traces_of(&mesh, &alice.nickname), traces_of(&mesh, "bob")];
    assert_eq!(after, before, "an ask leaves no trace on an agent");

    report_progress(&mesh, &task, &["completed", "--text", "done"]);
    assert!(
        becomes(CONNECT_TIMEOUT, || told_by_both(
            &mesh,
            "TASK_STATE_COMPLETED"
        )
        .is_some()),
        "both tell of the end for a while: {}",
        telemetry_of(&mesh)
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
fn the_screen_of_a_machine_with_no_gossip_says_how_to_give_one() {
    let empty = std::env::temp_dir().join(format!("observer-none-{}", std::process::id()));
    let output = test_cmd()
        .env("AGENT_GOSSIP_RUNTIME_DIR", &empty)
        .arg("topology")
        .output()
        .expect("the command failed to spawn");
    let _ = std::fs::remove_dir_all(&empty);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "there is nothing to show: {said}");
    assert!(
        said.contains("agent-gossip topology <gossip id"),
        "got: {said}"
    );
}
