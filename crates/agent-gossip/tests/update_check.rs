#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures as common;
use common::{KillOnDrop, test_cmd, tmp_log};

const ANSWER: &str =
    r#"{"latest":"99.0.0","outdated":true,"url":"https://agent-gossip.com/docs/updating/"}"#;
const LINE: &str =
    "is out of date (latest 99.0.0). Update: https://agent-gossip.com/docs/updating/";

#[derive(Clone, Copy)]
enum Behavior {
    Answer,
    Hang,
}

/// A stub of the version endpoint on a loopback port that counts the requests it gets.
struct Stub {
    port: u16,
    hits: Arc<AtomicUsize>,
}

impl Stub {
    fn start(behavior: Behavior) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback is always bindable");
        let port = listener
            .local_addr()
            .expect("a bound socket has an address")
            .port();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || serve(stream, behavior));
            }
        });
        Self { port, hits }
    }

    fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}/api/version", self.port)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn serve(mut stream: TcpStream, behavior: Behavior) {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    match behavior {
        Behavior::Answer => {
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                ANSWER.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
        Behavior::Hang => std::thread::sleep(Duration::from_secs(30)),
    }
}

/// `test_cmd()` with the check on: the suite sets the opt-out for every other test, and GitHub
/// Actions exports `CI=true`, so each is cleared here or the request would be skipped silently.
fn checking_cmd(stub: &Stub) -> Command {
    let mut command = test_cmd();
    for variable in ["AGENT_GOSSIP_NO_UPDATE_CHECK", "DO_NOT_TRACK", "CI"] {
        command.env_remove(variable);
    }
    command.env("AGENT_GOSSIP_VERSION_ENDPOINT", stub.endpoint());
    command
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = tmp_log(tag).with_extension("d");
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        Self(dir)
    }

    fn state_path(&self) -> PathBuf {
        self.0.join("session.json")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A loopback `create` with a state file, with the check off: it is the daemon, and `ready` is
/// what asks.
fn start_daemon(scratch: &Scratch, name: &str) -> KillOnDrop {
    let mut command = test_cmd();
    command.args([
        "create",
        "--name",
        name,
        "--lookup",
        "loopback",
        "--state-file",
    ]);
    command.arg(scratch.state_path());
    command.stdin(Stdio::null());
    command.stdout(Stdio::null());
    command.stderr(Stdio::null());
    KillOnDrop::new(command.spawn().expect("the test build produced the binary"))
}

fn run_ready(mut command: Command, scratch: &Scratch) -> (std::process::Output, Duration) {
    command
        .args(["ready", "--timeout-secs", "30", "--state-file"])
        .arg(scratch.state_path());
    let started = Instant::now();
    let output = command
        .output()
        .expect("the test build produced the binary");
    (output, started.elapsed())
}

fn last_json_line(output: &std::process::Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .last()
        .unwrap_or_else(|| panic!("ready printed nothing: {output:?}"));
    serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}"))
}

#[test]
fn ready_carries_the_update_after_a_state_file_launch() {
    let stub = Stub::start(Behavior::Answer);
    let scratch = Scratch::new("update-ready");
    let _daemon = start_daemon(&scratch, "update-ready");

    let (output, _) = run_ready(checking_cmd(&stub), &scratch);

    assert!(output.status.success(), "{output:?}");
    let ready = last_json_line(&output);
    let display = ready["update"]["display"]
        .as_str()
        .expect("the ready JSON of an outdated binary names the line to print");
    assert!(display.starts_with("⚠️ agent-gossip "), "{display}");
    assert!(display.ends_with(LINE), "{display}");
    assert_eq!(
        ready["update"]["latest"], "99.0.0",
        "the notice carries the latest version the stub named"
    );
    assert_eq!(stub.hits(), 1, "one request per join");
}

#[test]
fn a_slow_endpoint_adds_at_most_its_budget_and_no_update() {
    let stub = Stub::start(Behavior::Hang);
    let scratch = Scratch::new("update-slow");
    let _daemon = start_daemon(&scratch, "update-slow");
    // The daemon is ready before the timed run, so the run is the check and nothing else.
    let (warm, _) = run_ready(test_cmd(), &scratch);
    assert!(warm.status.success(), "{warm:?}");

    let (output, elapsed) = run_ready(checking_cmd(&stub), &scratch);

    assert!(
        output.status.success(),
        "the join still succeeds: {output:?}"
    );
    assert!(
        last_json_line(&output).get("update").is_none(),
        "a check that got no answer adds no update"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "the check is bounded at 1.5 s, and it took {elapsed:?}"
    );
    assert_eq!(stub.hits(), 1, "the check was tried once");
}

#[test]
fn a_failed_start_returns_at_once_without_waiting_for_the_check() {
    let stub = Stub::start(Behavior::Hang);
    let scratch = Scratch::new("update-failed");
    let mut create = test_cmd();
    create.args([
        "create",
        "--max-connections",
        "4",
        "--lookup",
        "loopback",
        "--state-file",
    ]);
    create.arg(scratch.state_path());
    let failed: std::process::Output = create.output().expect("the test build produced the binary");
    assert!(!failed.status.success(), "{failed:?}");

    let (output, elapsed) = run_ready(checking_cmd(&stub), &scratch);

    assert!(!output.status.success(), "{output:?}");
    assert!(
        elapsed < Duration::from_millis(1400),
        "ready must not wait the 1.5 s of the check for a daemon that ended: {elapsed:?}"
    );
}

#[test]
fn the_suite_default_and_each_opt_out_variable_make_no_request() {
    let stub = Stub::start(Behavior::Answer);
    let scratch = Scratch::new("update-optout");
    let _daemon = start_daemon(&scratch, "update-optout");

    let mut default = test_cmd();
    default.env("AGENT_GOSSIP_VERSION_ENDPOINT", stub.endpoint());
    let (by_default, _) = run_ready(default, &scratch);
    assert!(by_default.status.success(), "{by_default:?}");
    assert!(
        last_json_line(&by_default).get("update").is_none(),
        "the suite default makes no request"
    );

    for variable in ["AGENT_GOSSIP_NO_UPDATE_CHECK", "DO_NOT_TRACK", "CI"] {
        let mut command = checking_cmd(&stub);
        command.env(variable, "1");
        let (opted_out, _) = run_ready(command, &scratch);
        assert!(opted_out.status.success(), "{variable}: {opted_out:?}");
        assert!(
            last_json_line(&opted_out).get("update").is_none(),
            "{variable}=1 turns the check off"
        );
    }

    let mut falsy = checking_cmd(&stub);
    falsy.env("CI", "false");
    let (output, _) = run_ready(falsy, &scratch);
    assert!(
        last_json_line(&output).get("update").is_some(),
        "CI=false checks"
    );
    assert_eq!(stub.hits(), 1, "only the falsy CI value made a request");
}

#[test]
fn a_direct_create_prints_the_line_to_stderr_and_keeps_running() {
    let stub = Stub::start(Behavior::Answer);
    let mut command = checking_cmd(&stub);
    command
        .args(["create", "--lookup", "loopback"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = KillOnDrop::new(command.spawn().expect("the test build produced the binary"));
    let stderr = child
        .stderr
        .take()
        .expect("the command above set stderr to piped, so the handle is there");

    // Read as it arrives: the daemon never exits by itself, so `.output()` would wait forever.
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    let line = loop {
        let line = receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("the update line arrives on stderr");
        if line.contains("out of date") {
            break line;
        }
    };

    assert!(line.ends_with(LINE), "{line}");
    assert!(
        child.try_wait().expect("the child can be polled").is_none(),
        "the daemon keeps running"
    );
    assert_eq!(stub.hits(), 1, "one request per daemon start");
}

struct Mcp {
    child: KillOnDrop,
    stdin: std::process::ChildStdin,
    reader: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn spawn(stub: &Stub) -> Self {
        let mut command = checking_cmd(stub);
        command
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child: Child = command.spawn().expect("the test build produced the binary");
        let stdin = child
            .stdin
            .take()
            .expect("the command above set stdin to piped, so the handle is there");
        let stdout = child
            .stdout
            .take()
            .expect("the command above set stdout to piped, so the handle is there");
        let mut mcp = Self {
            child: KillOnDrop::new(child),
            stdin,
            reader: BufReader::new(stdout),
            next_id: 1,
        };
        mcp.send(
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"0.0.1"}}}"#,
        );
        mcp.read_response(0);
        mcp.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        mcp
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}")
            .expect("the server lives until the test drops it, so the pipe is open");
    }

    fn read_response(&mut self, id: u64) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            assert!(Instant::now() < deadline, "no response for id {id}");
            let mut line = String::new();
            let read = self
                .reader
                .read_line(&mut line)
                .expect("the pipe stays open while the server lives");
            assert!(read > 0, "the server closed stdout: {:?}", self.child.id());
            let parsed: serde_json::Value = serde_json::from_str(line.trim())
                .expect("the server writes only JSON-RPC lines to stdout");
            if parsed["id"].as_u64() == Some(id) {
                return parsed;
            }
        }
    }

    fn call_response(&mut self, name: &str, arguments: &serde_json::Value) -> serde_json::Value {
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        });
        self.send(&request.to_string());
        self.read_response(id)
    }

    fn call(&mut self, name: &str, arguments: &serde_json::Value) -> serde_json::Value {
        let response = self.call_response(name, arguments);
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name} failed: {response}"));
        serde_json::from_str(text).expect("every tool of this server returns one JSON text")
    }
}

#[test]
fn mcp_create_carries_the_update_and_a_rejoin_makes_no_second_request() {
    let stub = Stub::start(Behavior::Answer);
    let mut mcp = Mcp::spawn(&stub);

    let created = mcp.call(
        "create_gossip",
        &serde_json::json!({ "name": "update-mcp", "lookup": ["loopback"] }),
    );
    assert!(
        created["update"]["display"]
            .as_str()
            .is_some_and(|display| display.ends_with(LINE)),
        "{created}"
    );
    assert_eq!(stub.hits(), 1, "the create made one request");

    let rejoined = mcp.call(
        "join_gossip",
        &serde_json::json!({ "gossip": created["gossip"], "nickname": created["nickname"] }),
    );
    assert_eq!(
        rejoined["gossip"], created["gossip"],
        "a rejoin of the same gossip returns the same session"
    );
    assert!(
        rejoined.get("update").is_none(),
        "an idempotent rejoin carries no update"
    );
    assert_eq!(stub.hits(), 1, "an idempotent rejoin makes no request");
}

#[test]
fn mcp_create_without_an_answer_has_no_update_field() {
    let stub = Stub::start(Behavior::Hang);
    let mut mcp = Mcp::spawn(&stub);
    let started = Instant::now();

    let created = mcp.call(
        "create_gossip",
        &serde_json::json!({ "name": "update-mcp-slow", "lookup": ["loopback"] }),
    );

    assert!(created.get("update").is_none(), "{created}");
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_failed_mcp_join_returns_at_once_without_waiting_for_the_check() {
    let answering = Stub::start(Behavior::Answer);
    let mut creator = Mcp::spawn(&answering);
    let created = creator.call(
        "create_gossip",
        &serde_json::json!({ "name": "update-pw", "password": "hunter2", "lookup": ["loopback"] }),
    );
    let hanging = Stub::start(Behavior::Hang);
    let mut joiner = Mcp::spawn(&hanging);
    let started = Instant::now();

    // No password: the join fails before it reaches the network.
    let response = joiner.call_response(
        "join_gossip",
        &serde_json::json!({ "gossip": created["gossip"] }),
    );

    let elapsed = started.elapsed();
    assert!(
        response["result"]["isError"] == true || response.get("error").is_some(),
        "a passworded gossip refuses a join with no password: {response}"
    );
    assert!(
        elapsed < Duration::from_millis(1400),
        "a failed join must not wait the 1.5 s of the check: {elapsed:?}"
    );
}
