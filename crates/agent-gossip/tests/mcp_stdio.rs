//! Integration tests: `agent-gossip mcp` over stdio.
//!
//! Spawns the binary, pipes in JSON-RPC, asserts the server's
//! responses. These are the reliability guarantees we make at the
//! MCP surface.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use agent_gossip::Cursor;
use agent_gossip_test_fixtures as common;
use common::{CONNECT_TIMEOUT, MSG_TIMEOUT, POLL, flag_args, test_cmd, tmp_log};
use habilis_network::util::{self, process};

static RUNTIME_BASE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The before-anything seq cursor. Passing `0` as `after` returns the full
/// buffered log and, being an *explicit* override, never advances the
/// session's implicit cursor — the only way tests can inspect every event
/// without disturbing cursor state.
const FROM_START: &str = "start";

/// Wrapper that spawns the binary, streams a conversation, and
/// collects responses keyed by id. Tests drive it synchronously.
struct McpClient {
    child: Child,
    /// `None` once the test closed it, which ends the server the way a harness that exits does.
    stdin: Option<ChildStdin>,
    /// The lines of stdout, read on their own thread so a wait can end at its deadline while the server
    /// writes nothing.
    lines: mpsc::Receiver<String>,
    holds: mpsc::Sender<Hold>,
    runtime_base: PathBuf,
    owns_runtime_base: bool,
}

impl McpClient {
    fn spawn() -> Self {
        Self::spawn_with_args(&[])
    }

    /// Spawn the MCP server without performing the handshake — for tests that
    /// assert on the `initialize` response itself.
    fn spawn_raw() -> Self {
        Self::spawn_raw_with_args(&[])
    }

    fn spawn_raw_with_args(extra: &[&str]) -> Self {
        let seq = RUNTIME_BASE_SEQ.fetch_add(1, Ordering::Relaxed);
        let runtime_base = PathBuf::from(format!("/tmp/agm-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&runtime_base);
        fs::create_dir_all(&runtime_base).expect("create isolated mcp runtime_base");
        Self::spawn_raw_in_runtime_base(runtime_base, true, extra)
    }

    fn spawn_raw_in_runtime_base(
        runtime_base: PathBuf,
        owns_runtime_base: bool,
        extra: &[&str],
    ) -> Self {
        let mut command = test_cmd();
        command
            .arg("--runtime-base")
            .arg(&runtime_base)
            .arg("mcp")
            .args(extra);
        Self::start(command, runtime_base, owns_runtime_base)
    }

    /// Spawn and initialize the MCP server the way a harness runs it: the
    /// runtime folder comes from the environment, so no test override is set,
    /// and the server leaves its daemons running when it exits.
    fn spawn_as_installed(runtime_base: PathBuf) -> Self {
        let mut command = test_cmd();
        command
            .env("AGENT_GOSSIP_RUNTIME_DIR", &runtime_base)
            .arg("mcp");
        let mut client = Self::start(command, runtime_base, false);
        client.handshake();
        client
    }

    fn start(
        mut command: std::process::Command,
        runtime_base: PathBuf,
        owns_runtime_base: bool,
    ) -> Self {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child: Child = command
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn agent-gossip mcp");
        let stdin = child
            .stdin
            .take()
            .expect("the child was spawned with a piped stdin, so the handle is present");
        let stdout = child
            .stdout
            .take()
            .expect("the child was spawned with a piped stdout, so the handle is present");
        let (sender, lines) = mpsc::channel();
        let (holds, held) = mpsc::channel();
        std::thread::spawn(move || forward_lines(stdout, &sender, &held));
        McpClient {
            child,
            stdin: Some(stdin),
            lines,
            holds,
            runtime_base,
            owns_runtime_base,
        }
    }

    /// The next line of stdout before `deadline`. A server that closed stdout fails the test, and so does
    /// one that writes no whole line in time.
    fn next_line(&self, deadline: Instant, waiting_for: &str) -> String {
        line_before(&self.lines, deadline, waiting_for)
    }

    /// Stop the reader at the first bytes of the next line of stdout, so the server stays in the write
    /// of a line that is longer than the pipe. The first receiver gets a value when those bytes are
    /// there. The reader goes on when the sender is dropped.
    fn hold_next_line(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (begun, has_begun) = mpsc::channel();
        let (release, released) = mpsc::channel();
        self.holds
            .send(Hold { begun, released })
            .expect("the reader thread lives as long as the server");
        (has_begun, release)
    }

    /// Close stdin, as a harness that exits does, and wait for the server to end.
    fn close_and_wait(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self
                .child
                .try_wait()
                .expect("the server can be polled")
                .is_some()
            {
                return;
            }
            std::thread::sleep(POLL);
        }
        panic!("the server did not exit within 10 s after its stdin closed");
    }

    fn spawn_in_runtime_base(runtime_base: PathBuf) -> Self {
        let mut client = Self::spawn_raw_in_runtime_base(runtime_base, false, &[]);
        client.handshake();
        client
    }

    /// Spawn the server under a `sh` wrapper, which the server records as its session, so it is
    /// another agent session than every server this test process starts directly: a session is in
    /// one gossip at a time, and 2 members of one room need 2 sessions.
    fn spawn_wrapped_in_runtime_base(runtime_base: PathBuf, owns_runtime_base: bool) -> Self {
        let mut wrapper = std::process::Command::new("sh");
        // The trailing command keeps the shell alive as the parent of the server.
        wrapper.arg("-c").arg("\"$@\"; exit $?").arg("sh");
        wrapper
            .arg(common::bin())
            .arg("--runtime-base")
            .arg(&runtime_base)
            .arg("mcp");
        let mut client = Self::start(wrapper, runtime_base, owns_runtime_base);
        client.handshake();
        client
    }

    fn handshake(&mut self) {
        self.send(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"0.0.1"}}}"#,
        );
        let _ = self.recv_until_response(1);
        self.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    }

    /// Spawn the MCP server with extra `mcp`-subcommand flags (e.g. the hidden
    /// `--directory-private` so the directory path runs on the loopback ladder).
    fn spawn_with_args(extra: &[&str]) -> Self {
        let mut client = Self::spawn_raw_with_args(extra);
        client.handshake();
        client
    }

    fn send(&mut self, line: &str) {
        let stdin = self
            .stdin
            .as_mut()
            .expect("the test sends only before it closes stdin");
        writeln!(stdin, "{line}").expect("write stdin");
    }

    /// Wait (bounded) for a JSON-RPC response with the given id.
    /// Returns the parsed value. Intermediate notifications are
    /// skipped.
    fn recv_until_response(&mut self, id: u64) -> serde_json::Value {
        self.recv_until_response_within(id, Duration::from_secs(20))
    }

    fn recv_until_response_within(&mut self, id: u64, limit: Duration) -> serde_json::Value {
        let deadline = Instant::now() + limit;
        loop {
            let line = self.next_line(deadline, &format!("response id={id}"));
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parsed: serde_json::Value = serde_json::from_str(trimmed)
                .unwrap_or_else(|err| panic!("stdout line not JSON: {err}\nline: {trimmed}"));
            if parsed.get("id").and_then(serde_json::Value::as_u64) == Some(id) {
                return parsed;
            }
            // Otherwise it's a notification — skip.
        }
    }

    /// Send each tool call without a wait, then wait for all of the responses,
    /// so the server handles the calls at the same time.
    fn tool_calls_at_once(&mut self, calls: &[(u64, &str, serde_json::Value)]) -> usize {
        for (id, name, args) in calls {
            let request = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": args }
            });
            self.send(&request.to_string());
        }
        let mut pending: Vec<u64> = calls.iter().map(|(id, _, _)| *id).collect();
        let deadline = Instant::now() + Duration::from_secs(40);
        while !pending.is_empty() {
            let line = self.next_line(deadline, &format!("the answers to calls {pending:?}"));
            let parsed: Option<serde_json::Value> = serde_json::from_str(line.trim()).ok();
            let answered =
                parsed.and_then(|value| value.get("id").and_then(serde_json::Value::as_u64));
            pending.retain(|id| Some(*id) != answered);
        }
        calls.len()
    }

    /// Simple tool call: send and return the matching response,
    /// skipping any notifications that arrive in the meantime.
    fn tool_call(&mut self, id: u64, name: &str, args: &serde_json::Value) -> serde_json::Value {
        self.send_tool_call(id, name, args);
        self.recv_until_response(id)
    }

    /// Send a tool call without a wait for its response. A `create_gossip` that names no lookup and
    /// no advertise stays on loopback, because the default lookup reaches the public network.
    fn send_tool_call(&mut self, id: u64, name: &str, args: &serde_json::Value) {
        let mut args = args.clone();
        let names_no_lookup = args.get("lookup").is_none() && args.get("advertise").is_none();
        if name == "create_gossip" && names_no_lookup {
            args["lookup"] = serde_json::json!(["loopback"]);
        }
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        });
        self.send(&request.to_string());
    }

    /// Shorthand for the `create_gossip` + extract-id ritual that
    /// opens almost every integration test. Returns
    /// `(mesh_id, nickname)`.
    fn create_and_get_mesh(&mut self, id: u64) -> (String, String) {
        let created = tool_result_json(&self.tool_call(
            id,
            "create_gossip",
            &serde_json::json!({ "name": "mcptest" }),
        ))
        .expect("create_gossip must succeed");
        let mesh = created["gossip"]
            .as_str()
            .expect("create_gossip result must include mesh")
            .to_string();
        assert_eq!(
            created["name"].as_str(),
            Some("mcptest"),
            "create_gossip result must echo back the name"
        );
        let nickname = created["nickname"]
            .as_str()
            .expect("create_gossip result must include nickname")
            .to_string();
        (mesh, nickname)
    }
}

/// Send each line of `stdout` to `sender` until the server closes it or the client is gone.
fn line_before(lines: &mpsc::Receiver<String>, deadline: Instant, waiting_for: &str) -> String {
    let now = Instant::now();
    assert!(now < deadline, "timed out waiting for {waiting_for}");
    match lines.recv_timeout(deadline - now) {
        Ok(line) => line,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for {waiting_for}"),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("server closed stdout while waiting for {waiting_for}")
        }
    }
}

/// A server that writes lines faster than the test reads them always has one queued, and a receive with
/// no time left still takes it. Only a check of the deadline before the read ends such a wait.
#[test]
#[should_panic(expected = "timed out waiting for a response")]
fn a_wait_past_its_deadline_times_out_while_lines_are_queued() {
    let (sender, lines) = mpsc::channel();
    sender
        .send("{}".to_owned())
        .expect("the receiver lives until the end of the test");

    let _ = line_before(&lines, Instant::now(), "a response");
}

/// A stop of the reader of stdout, from [`McpClient::hold_next_line`].
struct Hold {
    begun: mpsc::Sender<()>,
    released: mpsc::Receiver<()>,
}

fn forward_lines(
    stdout: std::process::ChildStdout,
    sender: &mpsc::Sender<String>,
    holds: &mpsc::Receiver<Hold>,
) {
    let mut reader = BufReader::new(stdout);
    while reader.fill_buf().is_ok_and(|bytes| !bytes.is_empty()) {
        if let Ok(hold) = holds.try_recv() {
            let _ = hold.begun.send(());
            let _ = hold.released.recv();
        }
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let line = line.trim_end().to_owned();
        if sender.send(line).is_err() {
            return;
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        // The server first: a server that still runs can start a daemon after the records are read.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.owns_runtime_base {
            common::stop_daemons_of(&self.runtime_base);
            let _ = fs::remove_dir_all(&self.runtime_base);
        }
    }
}

/// Helper: extract the JSON payload from a successful tool call
/// response. Returns None if the response is an error or the shape
/// is unexpected.
fn tool_result_json(response: &serde_json::Value) -> Option<serde_json::Value> {
    serde_json::from_str(&tool_result_text(response)?).ok()
}

fn tool_result_text(response: &serde_json::Value) -> Option<String> {
    let content = response
        .get("result")?
        .get("content")?
        .as_array()?
        .first()?;
    Some(content.get("text")?.as_str()?.to_string())
}

fn tool_error(response: &serde_json::Value) -> Option<String> {
    // Either a JSON-RPC error (invalid args / not in mesh) or
    // `isError: true` in the result content.
    let error = response.get("error");
    let error_message = error
        .and_then(|error_obj| error_obj.get("message"))
        .and_then(|message| message.as_str());
    if let Some(message) = error_message {
        return Some(message.to_string());
    }
    let is_error = response
        .get("result")
        .and_then(|result| result.get("isError"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if is_error {
        let result = response.get("result");
        let content = result
            .and_then(|result| result.get("content"))
            .and_then(|content| content.as_array());
        let text = content
            .and_then(|arr| arr.first())
            .and_then(|content| content.get("text"));
        return Some(
            text.and_then(|text| text.as_str())
                .unwrap_or("unknown tool error")
                .to_string(),
        );
    }
    None
}

/// Spawn two MCP clients, have the first create a private mesh
/// and the second join it, then block until gossip has linked them
/// (creator sees the joiner's `joined` presence in its buffer).
/// Returns `(creator, joiner, mesh_id, creator_nickname)`.
///
/// Id reservations (so tests can't collide with our probes):
/// - `base_id + 0` — creator's `create_gossip`
/// - `base_id + 1` — joiner's `join_gossip`
/// - `base_id + 90_000 .. base_id + 90_050` — linkage-probe `fetch_messages`
///   on the creator. Tests must keep their own ids below that offset.
///
/// The probe polls every 100ms for up to 10s. This is deterministic
/// on both fast and loaded machines — no fixed fudge factor.
fn create_pair(base_id: u64) -> (McpClient, McpClient, String, String) {
    create_pair_with(base_id, &[])
}

/// Like [`create_pair`] but spawns the creator with extra `mcp` flags (e.g. a
/// short `--ping-window-secs` so a `ping` round finalizes fast).
fn create_pair_with(base_id: u64, creator_args: &[&str]) -> (McpClient, McpClient, String, String) {
    let mut creator = McpClient::spawn_with_args(creator_args);
    let mut joiner = McpClient::spawn();
    let (mesh, creator_nick) = creator.create_and_get_mesh(base_id);
    tool_result_json(&joiner.tool_call(
        base_id + 1,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh }),
    ))
    .expect("join_gossip must succeed");

    // Poll the joiner's buffer until it contains a message authored
    // by the creator — the only unambiguous signal that iroh's
    // gossip has linked the two nodes. Once this lands, the
    // creator's initial `joined` (re-)announce has propagated and
    // any subsequent broadcast from the joiner will reach the
    // creator. Use FROM_START (seq 0) on `after` so the implicit cursor
    // doesn't hide buffered events (fetch_messages returns the full
    // buffer) and, being explicit, doesn't advance the implicit cursor.
    // Suite-wide peer-link budget (shared with the other integration
    // binaries) — generous enough for threaded `cargo test` contention.
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut probe_id = base_id + 90_000;
    loop {
        let fetched = tool_result_json(&joiner.tool_call(
            probe_id,
            "fetch_messages",
            &serde_json::json!({ "after": FROM_START }),
        ))
        .expect("linkage-probe fetch_messages must succeed");
        let linked: bool = fetched["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|message| {
                message.get("author").and_then(|value| value.as_str())
                    == Some(creator_nick.as_str())
            });
        if linked {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "peers did not link within CONNECT_TIMEOUT; joiner buffer: {}",
            fetched["messages"]
        );
        probe_id += 1;
        std::thread::sleep(Duration::from_millis(100));
    }

    // Linkage above only proves the broadcast path carries the creator's traffic. A *directed*
    // call (`a2a_call --to`) is also sealed to the seal key of the creator, which the daemon holds
    // once the signed `PeerInfo` of the creator has arrived, and the reply is sealed back the same
    // way. So probe with a `ListTasks` call until a round trip completes, or every directed call
    // in this binary races the keys — the subprocess twin of `InProcNode::await_peer_card`.
    let probe_deadline = Instant::now() + MSG_TIMEOUT;
    let mut call_id = base_id + 91_000;
    loop {
        let raw = joiner.tool_call(
            call_id,
            "a2a_call",
            &serde_json::json!({
                "to": creator_nick,
                "method": "ListTasks",
                "params": {},
                "timeout_secs": 10,
            }),
        );
        if tool_result_json(&raw).is_some_and(|response| response.get("result").is_some()) {
            break;
        }
        assert!(
            Instant::now() < probe_deadline,
            "no directed round trip to the creator completed; the last answer: {raw}"
        );
        call_id += 1;
        std::thread::sleep(POLL);
    }

    (creator, joiner, mesh, creator_nick)
}

// ─── password ────────────────────────────────────────────────────

/// A passworded mesh over MCP: `create_gossip` takes `password`;
/// `join_gossip` without it (or with the wrong one) is an `invalid_params`
/// error naming the requirement — the server never prompts — and the right
/// password joins.
#[test]
fn join_mesh_requires_the_password() {
    let mut creator = McpClient::spawn();
    let created = tool_result_json(&creator.tool_call(
        7000,
        "create_gossip",
        &serde_json::json!({ "name": "mcp-pw", "password": "hunter2" }),
    ))
    .expect("passworded create_gossip must succeed");
    let mesh = created["gossip"].as_str().expect("mesh id").to_string();

    let mut joiner = McpClient::spawn();
    let missing =
        tool_error(&joiner.tool_call(7001, "join_gossip", &serde_json::json!({ "gossip": mesh })))
            .expect("join without password must error");
    assert!(
        missing.contains("password-protected"),
        "error must name the requirement: {missing}"
    );

    let wrong = tool_error(&joiner.tool_call(
        7002,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "password": "hunter3" }),
    ))
    .expect("join with a wrong password must error");
    assert!(
        wrong.contains("wrong password"),
        "error must say wrong password: {wrong}"
    );

    tool_result_json(&joiner.tool_call(
        7003,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "password": "hunter2" }),
    ))
    .expect("join with the right password must succeed");

    tool_result_json(&joiner.tool_call(
        7004,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh }),
    ))
    .expect("a session that is in the room asks for no password again");
}

/// A locked invite names no room before its password, so the server answers the terminal command and redeems nothing.
#[test]
fn a_locked_invite_without_its_password_answers_the_terminal_command() {
    let mut joiner = McpClient::spawn();
    let base = joiner.runtime_base.clone();
    // The host is of another session, so it does not count as the room of the joiner.
    let orphan = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 600 >/dev/null 2>&1 & echo $!")
        .output()
        .expect("sh is on every test host");
    let host_owner: u32 = String::from_utf8_lossy(&orphan.stdout)
        .trim()
        .parse()
        .expect("the shell prints the pid of the orphan sleep");
    let owner = host_owner.to_string();
    let host = start_cli_room(
        &base,
        &owner,
        &[
            "--name",
            "locked-invite",
            "--invite-only",
            "--password=letmein",
        ],
    );
    let gossip = host["gossip"]
        .as_str()
        .expect("the state file names the gossip");
    let nickname = host["nickname"]
        .as_str()
        .expect("the state file names the host");
    let minted = run_cli(
        &base,
        &["invite", "--gossip", gossip, "--nickname", nickname],
    );
    let minted_json: serde_json::Value =
        serde_json::from_slice(&minted.stdout).expect("the invite command prints JSON");
    let token = minted_json["invite"]
        .as_str()
        .expect("the creator holds the issuer key, so the invite is minted");

    let answer = joiner.tool_call(7031, "join_gossip", &serde_json::json!({ "gossip": token }));
    if let Some(pid) = host["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()) {
        let _ = process::terminate(pid);
    }
    let _ = process::terminate(host_owner);
    let message = tool_error(&answer).expect("a locked invite takes no join without its password");
    let command = terminal_join_command_in(&message);
    assert!(
        command.iter().any(|word| word == token),
        "the user redeems the same invite: {command:?}"
    );
}

/// The password fallback of a join is for a room that needs a password and got none. Another refusal that happens to
/// name one, here by the path of the state file, reaches the agent as it is.
#[test]
fn a_refusal_of_an_open_room_is_no_password_refusal() {
    let mut creator = McpClient::spawn();
    let created = tool_result_json(&creator.tool_call(
        7010,
        "create_gossip",
        &serde_json::json!({ "name": "mcp-open" }),
    ))
    .expect("an open room for the joins below");
    let mesh = created["gossip"].as_str().expect("mesh id").to_string();

    let mut joiner = McpClient::spawn();
    let state = joiner.runtime_base.join("password-protected.json");
    let other = joiner.runtime_base.join("other.json");
    let join = |at: &std::path::Path| serde_json::json!({ "gossip": mesh, "state_file": at });
    tool_result_json(&joiner.tool_call(7011, "join_gossip", &join(&state)))
        .expect("an open room takes a join");

    let refused = tool_error(&joiner.tool_call(7012, "join_gossip", &join(&other)))
        .expect("a session holds 1 state file");
    assert!(
        refused.contains("leave first to rejoin with a different one"),
        "the refusal says why: {refused}"
    );
}

/// The refusal of a file that no run made reaches the agent in the words of the CLI, and the file stays.
#[test]
fn a_join_writes_over_no_file_at_its_state_file_that_no_run_made() {
    let mut creator = McpClient::spawn();
    let created = tool_result_json(&creator.tool_call(
        7040,
        "create_gossip",
        &serde_json::json!({ "name": "mcp-foreign" }),
    ))
    .expect("a room for the join below");
    let mesh = created["gossip"].as_str().expect("mesh id").to_string();
    let mut joiner = McpClient::spawn();
    let notes = joiner.runtime_base.join("notes.txt");
    let written = "keep me: a file that no run wrote\n";
    fs::write(&notes, written).expect("the runtime base is writable");

    let refused = tool_error(&joiner.tool_call(
        7041,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "state_file": notes }),
    ))
    .expect("a join that would write over the file");

    assert!(
        refused.contains("a start replaces only a file")
            && refused.contains(&notes.display().to_string()),
        "the refusal names the file and says why: {refused}"
    );
    let kept = fs::read_to_string(&notes).expect("the file is there");
    assert_eq!(kept, written, "the words of the user are not lost");
}

/// A refusal of a replaced session tells the agent to join again with the state file that it names, so each join tool
/// takes one.
#[test]
fn topic_gossip_keeps_the_member_beside_the_given_state_file() {
    let mut client = McpClient::spawn();
    let state = client.runtime_base.join("topic-member.json");
    tool_result_json(&client.tool_call(
        7020,
        "topic_gossip",
        &serde_json::json!({ "string": "mcp-topic-state-file", "state_file": state }),
    ))
    .expect("a member whose key has a place to be");
    assert!(
        state.with_extension("key").exists(),
        "the member key is beside the given state file"
    );
}

/// A wrong argument is the caller's error (`invalid_params`, -32602), not the server's: a
/// directory with no `advertise` would be dropped, and an invalid directory name cannot open.
#[test]
fn a_wrong_directory_argument_is_invalid_params() {
    let mut client = McpClient::spawn();
    let unadvertised = client.tool_call(
        7100,
        "create_gossip",
        &serde_json::json!({ "name": "not-listed", "directory": "team" }),
    );
    assert_eq!(
        unadvertised["error"]["code"], -32602,
        "a directory without advertise is refused: {unadvertised}"
    );
    let invalid = client.tool_call(
        7101,
        "discover_gossips",
        &serde_json::json!({ "directory": "x".repeat(40) }),
    );
    assert_eq!(
        invalid["error"]["code"], -32602,
        "an invalid directory name is the caller's error: {invalid}"
    );
}

// ─── stdout cleanliness ──────────────────────────────────────────

#[test]
fn mcp_stdout_is_pure_jsonrpc_through_full_lifecycle() {
    // Separate test that captures all stdout bytes and asserts every
    // non-empty line is JSON-RPC 2.0. Guards against any future
    // println! leak (the bug that motivated OutputMode::Silent).
    let mut command = test_cmd();
    command
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child: Child = command
        .stderr(Stdio::piped())
        .spawn()
        .expect("the built binary exists next to the test executable, so the process starts");
    let stdin = child
        .stdin
        .as_mut()
        .expect("the child was spawned with a piped stdin");
    for line in [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0.1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_gossip","arguments":{"name":"mcptest","lookup":["loopback"]}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"send_broadcast","arguments":{"text":"sanity"}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"leave_gossip","arguments":{}}}"#,
    ] {
        writeln!(stdin, "{line}").expect("the child stdin is open");
    }
    std::thread::sleep(Duration::from_secs(8));
    drop(child.stdin.take());
    let output = child
        .wait_with_output()
        .expect("the child exits after stdin closes, so collecting its output cannot hang or fail");
    let stdout = String::from_utf8_lossy(&output.stdout);

    let mut responses = 0;
    for (index, line) in stdout.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|err| {
            panic!(
                "line {index} not JSON — stdout pollution.\n  error: {err}\n  line: {line}\n  full stdout:\n{stdout}"
            )
        });
        assert_eq!(
            parsed.get("jsonrpc").and_then(|value| value.as_str()),
            Some("2.0"),
            "line {index} is not a JSON-RPC 2.0 response"
        );
        responses += 1;
    }
    assert!(
        responses >= 4,
        "expected >=4 JSON-RPC responses, got {responses}"
    );
}

/// The `merge` field of `apply_state_merge` must not promise what the tool refuses: a top-level merge
/// that is not an object is refused (the document root is a map), so the field text says that the top
/// level is an object, and that a non-object value replaces the key that it sits under.
#[test]
fn the_merge_field_text_says_that_the_top_level_is_an_object() {
    let mut client = McpClient::spawn();
    client.send(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    let response = client.recv_until_response(2);
    let tools = response["result"]["tools"]
        .as_array()
        .expect("tools/list answers with a list of tools");
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == "apply_state_merge")
        .expect("the tool list holds apply_state_merge");
    let field = tool["inputSchema"]["properties"]["merge"]["description"]
        .as_str()
        .expect("the merge field has a description");
    assert!(
        !field.contains("replaces the target"),
        "the field text still says that a non-object value replaces the target: {field}"
    );
    assert!(
        field.contains("top-level") && field.contains("must be an object"),
        "the field text must say that the top-level merge must be an object: {field}"
    );
}

// ─── idempotency + error paths ───────────────────────────────────

#[test]
fn tools_require_session_and_error_when_absent() {
    let mut client = McpClient::spawn();
    for (id, tool) in [
        (10, "send_broadcast"),
        (11, "fetch_messages"),
        (12, "gossip_info"),
    ] {
        let args = if tool == "send_broadcast" {
            serde_json::json!({ "text": "hi" })
        } else {
            serde_json::json!({})
        };
        let response = client.tool_call(id, tool, &args);
        let err = tool_error(&response)
            .unwrap_or_else(|| panic!("{tool} without session should error, got: {response}"));
        assert!(
            err.contains("not in a gossip"),
            "{tool}: expected 'not in a gossip' error, got: {err}"
        );
    }
}

/// A `task_status` that the worker leg refuses fails on the MCP side with the
/// names of the tool's own arguments, before any task is looked up.
#[test]
fn task_status_refuses_an_incomplete_check_in_by_the_names_of_its_arguments() {
    let mut client = McpClient::spawn();
    let (_mesh, _nick) = client.create_and_get_mesh(1500);
    let task_id = "550e8400-e29b-41d4-a716-446655440000";
    let cases = [
        (
            serde_json::json!({ "state": "working", "note": "on it" }),
            "a working status needs a note and a progress",
        ),
        (
            serde_json::json!({ "state": "working", "progress": 50 }),
            "a working status needs a note and a progress",
        ),
        (
            serde_json::json!({ "state": "working", "note": "  ", "progress": 50 }),
            "a working status needs a note and a progress",
        ),
        (
            serde_json::json!({ "state": "input-required", "note": "which?", "progress": 50 }),
            "progress needs the state working",
        ),
        (
            serde_json::json!({ "state": "completed", "waiting_on": "user" }),
            "waiting_on needs the state working",
        ),
        (
            serde_json::json!({ "state": "working", "note": "on it", "progress": 5, "waiting_on": "peer" }),
            r#"waiting_on is "user" or "initiator""#,
        ),
        (
            serde_json::json!({ "state": "working", "note": "on it", "progress": 101 }),
            "progress",
        ),
    ];
    for (offset, (mut args, expected)) in cases.into_iter().enumerate() {
        args["task_id"] = serde_json::json!(task_id);
        let response = client.tool_call(1501 + offset as u64, "task_status", &args);
        let err = tool_error(&response)
            .unwrap_or_else(|| panic!("{args} is not a legal status, so it must be refused"));
        assert!(
            err.contains(expected),
            "{args}: the refusal must say {expected:?}, got: {err}"
        );
    }
}

/// A complete check-in, with its progress and a park, passes the
/// argument checks. The task is unknown on this node, so the call still
/// fails, but not on its arguments.
#[test]
fn task_status_accepts_a_complete_check_in_past_the_argument_checks() {
    let mut client = McpClient::spawn();
    let (_mesh, _nick) = client.create_and_get_mesh(1510);
    let response = client.tool_call(
        1511,
        "task_status",
        &serde_json::json!({
            "task_id": "550e8400-e29b-41d4-a716-446655440000",
            "state": "working",
            "note": "asked my user about the port",
            "progress": 40,
            "waiting_on": "initiator",
        }),
    );
    let err = tool_error(&response).unwrap_or_default();
    assert!(
        !err.contains("needs"),
        "a complete check-in must pass the argument checks, got: {err}"
    );
}

/// An artifact with no text and no file is refused by the MCP server.
#[test]
fn task_artifact_without_a_text_or_a_file_is_refused() {
    let mut client = McpClient::spawn();
    let (_mesh, _nick) = client.create_and_get_mesh(1520);
    for (offset, text) in ["", "   "].into_iter().enumerate() {
        let response = client.tool_call(
            1521 + offset as u64,
            "task_artifact",
            &serde_json::json!({
                "task_id": "550e8400-e29b-41d4-a716-446655440000",
                "text": text,
            }),
        );
        let err = tool_error(&response).unwrap_or_else(|| {
            panic!("an artifact of {text:?} carries nothing, so it must be refused")
        });
        assert!(
            err.contains("an artifact needs a text or a file"),
            "the refusal must say what is missing, got: {err}"
        );
    }
}

#[test]
fn mesh_version_works_without_a_session() {
    let mut client = McpClient::spawn();
    // Unlike the messaging tools, version is a local check — no mesh needed.
    let response = client.tool_call(30, "gossip_version", &serde_json::json!({}));
    let json = tool_result_json(&response).expect("gossip_version should return a JSON result");
    assert!(
        json["version"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "gossip_version must report a non-empty build string, got: {json}"
    );
}

#[test]
fn mesh_manual_returns_the_manual_without_a_session() {
    let mut client = McpClient::spawn();
    let response = client.tool_call(31, "gossip_manual", &serde_json::json!({}));
    let text = tool_result_text(&response).expect("gossip_manual should return text content");
    assert!(
        text.contains("COMMANDS") && text.contains("JSON EVENTS"),
        "gossip_manual must return the full manual, got {} chars",
        text.len()
    );
}

#[test]
fn initialize_carries_behavioral_instructions() {
    // A capable client shows the server's `instructions` to its agent at the handshake, so the
    // agent needs nothing installed beside the server.
    let mut client = McpClient::spawn_raw();
    client.send(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0.1"}}}"#,
    );
    let response = client.recv_until_response(1);
    let instructions = response["result"]["instructions"]
        .as_str()
        .expect("initialize result must carry instructions");
    assert!(
        instructions.contains("fetch_messages") && instructions.contains("gossip_manual"),
        "instructions must teach the poll loop and point to gossip_manual"
    );
}

#[test]
fn create_mesh_twice_errors_cleanly() {
    let mut client = McpClient::spawn();
    let first = client.tool_call(
        20,
        "create_gossip",
        &serde_json::json!({ "name": "twice1", "nickname": "first-one" }),
    );
    let first_json = tool_result_json(&first).expect("first create_gossip should succeed");
    assert!(
        agent_gossip::MeshId::try_new(
            first_json["gossip"]
                .as_str()
                .expect("the JSON field is a string in this test")
        )
        .is_ok(),
        "create_gossip must return a valid mesh id, got {first_json}"
    );
    assert_eq!(
        first_json["name"].as_str(),
        Some("twice1"),
        "create_gossip must echo the requested name"
    );

    let second = client.tool_call(
        21,
        "create_gossip",
        &serde_json::json!({ "name": "twice2" }),
    );
    let error = tool_error(&second).expect("a session is in one gossip at a time");
    assert!(
        error.contains("already in #twice1 as `first-one` — leave first"),
        "the refusal names the room to leave, so nothing switches silently: {error}"
    );
    assert_eq!(
        second["error"]["code"], -32602,
        "the agent asked for a second room, which is its own mistake: {second}"
    );
}

#[test]
fn join_mesh_idempotent_for_same_mesh() {
    let mut client = McpClient::spawn();
    let (mesh, nickname) = client.create_and_get_mesh(30);

    // Idempotent: join the mesh we just created with the same
    // nickname → no error, same handle back.
    let rejoin = client.tool_call(
        31,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "nickname": nickname }),
    );
    let rejoin_json = tool_result_json(&rejoin).unwrap_or_else(|| {
        panic!("idempotent join_gossip should succeed, but got error response: {rejoin}")
    });
    assert_eq!(
        rejoin_json["gossip"].as_str(),
        Some(mesh.as_str()),
        "idempotent join must return the same mesh id"
    );
    assert_eq!(
        rejoin_json["nickname"].as_str(),
        Some(nickname.as_str()),
        "idempotent join must keep the original nickname"
    );

    // Different nickname on the same mesh → error.
    let conflict = client.tool_call(
        32,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "nickname": "someone-else" }),
    );
    let err = tool_error(&conflict).expect("different-nick join should error");
    assert!(
        err.contains("already in gossip"),
        "expected 'already in gossip' error, got: {err}"
    );
}

#[test]
fn join_with_invalid_input_errors_gracefully() {
    let mut client = McpClient::spawn();
    let response = client.tool_call(
        40,
        "join_gossip",
        &serde_json::json!({ "gossip": "not-a-mesh-id" }),
    );
    let err = tool_error(&response).expect("a malformed gossip id is rejected by the server, and the rejection arrives as a tool error");
    // Exact wording can vary; just confirm we got an error and no
    // crash. Server must still accept the next request.
    assert!(!err.is_empty(), "error message must not be empty");

    // Prove the server is still alive: call a benign tool.
    let info = client.tool_call(41, "gossip_info", &serde_json::json!({}));
    let err2 = tool_error(&info).expect("gossip_info with no session should error");
    assert!(
        err2.contains("not in a gossip"),
        "gossip_info without a session must say so, got: {err2}"
    );
}

#[test]
fn leave_without_session_is_noop() {
    let mut client = McpClient::spawn();
    let response = client.tool_call(50, "leave_gossip", &serde_json::json!({}));
    // Docs say: "no-op if not in one." Must succeed.
    let json = tool_result_json(&response)
        .expect("leaving is idempotent, so it reports success even when nothing was joined");
    assert_eq!(
        json["ok"],
        serde_json::json!(true),
        "leave without a session must report ok"
    );
}

/// A registry record that cannot be read hides a daemon that still runs. A leave that finds no daemon
/// only because the read failed must not report the room as left.
#[test]
fn a_leave_that_cannot_read_the_registry_is_not_ok() {
    use std::os::unix::fs::PermissionsExt;

    let mut client = McpClient::spawn();
    tool_result_json(&client.tool_call(
        70,
        "create_gossip",
        &serde_json::json!({ "name": "hidden", "nickname": "hidden-one" }),
    ))
    .expect("a loopback create needs no network and cannot fail");
    let registry = fs::read_dir(client.runtime_base.join("locks"))
        .expect("a daemon that serves has a lock in the registry");
    let locks: Vec<PathBuf> = registry
        .map(|entry| entry.expect("the locks folder is readable").path())
        .collect();
    let set_mode = |mode: u32| {
        for lock in &locks {
            fs::set_permissions(lock, fs::Permissions::from_mode(mode))
                .expect("the test owns the runtime folder");
        }
    };
    set_mode(0o000);
    let blind = client.tool_call(71, "leave_gossip", &serde_json::json!({}));
    set_mode(0o600);
    let confirmed = tool_result_json(&client.tool_call(72, "leave_gossip", &serde_json::json!({})));
    assert_ne!(
        tool_result_json(&blind).map(|result| result["ok"].clone()),
        Some(serde_json::Value::Bool(true)),
        "the daemon still runs, so the leave must not answer ok: {blind}"
    );
    assert_eq!(
        confirmed.map(|result| result["ok"].clone()),
        Some(serde_json::Value::Bool(true)),
        "a readable registry lets the next leave stop the daemon"
    );
}

#[test]
fn leave_then_create_cycle_works_within_one_server() {
    let mut client = McpClient::spawn();
    let first = tool_result_json(&client.tool_call(
        60,
        "create_gossip",
        &serde_json::json!({ "name": "cycle1" }),
    ))
    .expect("a loopback create needs no network and cannot fail");
    let first_mesh = first["gossip"]
        .as_str()
        .expect("the JSON field is a string in this test")
        .to_string();

    let _ = client.tool_call(61, "leave_gossip", &serde_json::json!({}));

    let second = tool_result_json(&client.tool_call(
        62,
        "create_gossip",
        &serde_json::json!({ "name": "cycle2" }),
    ))
    .expect("create after leave");
    assert_ne!(
        second["gossip"]
            .as_str()
            .expect("the JSON field is a string in this test"),
        first_mesh,
        "second create should mint a fresh mesh id"
    );
}

#[test]
fn create_mesh_with_granular_relay_succeeds() {
    // Granular lookups: naming `relay` opts into it directly with no other
    // lookup and no preset needed — a relay-only mesh creates fine.
    let mut client = McpClient::spawn();
    let response = client.tool_call(
        80,
        "create_gossip",
        &serde_json::json!({ "name": "relayp", "lookup": ["relay"], "relay_urls": ["https://relay.example/"] }),
    );
    let result = tool_result_json(&response)
        .expect("a relay lookup with an explicit relay URL is a valid combination");
    assert!(
        agent_gossip::MeshId::try_new(result["gossip"].as_str().unwrap_or_default()).is_ok(),
        "the server must return a mesh id that parses, or no peer could join it, got: {result}"
    );
}

#[test]
fn create_mesh_without_name_mints_random() {
    // `name` is optional, mirroring the CLI and the plugin/pi front-ends:
    // omit it and the server mints a random `word-word` name (and nickname).
    let mut client = McpClient::spawn();
    let response = client.tool_call(100, "create_gossip", &serde_json::json!({}));
    let result = tool_result_json(&response).expect("nameless create should succeed");
    assert!(
        agent_gossip::MeshId::try_new(result["gossip"].as_str().unwrap_or_default()).is_ok(),
        "the server must return a mesh id that parses, or no peer could join it, got: {result}"
    );
    assert!(
        !result["name"].as_str().unwrap_or_default().is_empty(),
        "expected a minted name, got: {result}"
    );
    assert!(
        !result["nickname"].as_str().unwrap_or_default().is_empty(),
        "expected a minted nickname, got: {result}"
    );
}

#[test]
fn create_mesh_with_unknown_lookup_errors() {
    let mut client = McpClient::spawn();
    let response = client.tool_call(
        90,
        "create_gossip",
        &serde_json::json!({ "name": "bogus1", "lookup": ["bogus"] }),
    );
    let err = tool_error(&response).expect("bogus lookup should error");
    // `lookup` is a typed enum array, so an unknown value is rejected at
    // parameter deserialization with the valid set named.
    assert!(
        err.contains("mdns") && err.contains("dht") && err.contains("relay"),
        "expected the error to name the valid lookups, got: {err}"
    );
}

#[test]
fn create_mesh_relay_transport_is_in_the_id() {
    // `relay` in the `transport` list lets payload fall back to the relay,
    // which is baked into the id — so it must differ from the same create
    // without it.
    let mut client = McpClient::spawn();
    let p2p = tool_result_json(&client.tool_call(
        110,
        "create_gossip",
        &serde_json::json!({ "name": "transp2p", "lookup": ["relay"], "transport": ["udp", "webrtc"] }),
    ))
    .expect("create without relay should succeed");
    let _ = client.tool_call(111, "leave_gossip", &serde_json::json!({}));

    let relayed = tool_result_json(&client.tool_call(
        112,
        "create_gossip",
        &serde_json::json!({ "name": "transrelay", "lookup": ["relay"], "transport": ["udp", "webrtc", "relay"] }),
    ))
    .expect("a relay lookup is accepted at create time without contacting the relay");

    let decoded: habilis_network::protocol::LockedMesh = relayed["gossip"]
        .as_str()
        .expect("the JSON field is a string in this test")
        .parse()
        .expect("valid mesh id");
    assert!(
        decoded
            .config()
            .transport
            .allows(habilis_network::protocol::Transport::Relay),
        "the decoded id must carry the relay-transport bit"
    );
    assert_ne!(
        p2p["gossip"]
            .as_str()
            .expect("the JSON field is a string in this test"),
        relayed["gossip"]
            .as_str()
            .expect("the JSON field is a string in this test"),
        "letting the relay carry payload must mint a different id"
    );
}

/// Create a gossip with `args` and decode the mesh id it returns.
fn created_mesh(
    client: &mut McpClient,
    request_id: u64,
    args: &serde_json::Value,
) -> habilis_network::protocol::LockedMesh {
    let created = tool_result_json(&client.tool_call(request_id, "create_gossip", args))
        .expect("create_gossip should succeed");
    let mesh = created["gossip"]
        .as_str()
        .expect("the result names the gossip id")
        .parse()
        .expect("valid mesh id");
    let _ = client.tool_call(request_id + 1, "leave_gossip", &serde_json::json!({}));
    mesh
}

fn app_policy(relay_transport: bool) -> habilis_network::protocol::TransportPolicy {
    habilis_network::protocol::TransportPolicy::default().relay_transport(relay_transport)
}

#[test]
fn create_mesh_loopback_transport_is_udp_webrtc_multihop() {
    let mut client = McpClient::spawn();
    let mesh = created_mesh(
        &mut client,
        150,
        &serde_json::json!({ "name": "defaulttransport", "lookup": ["loopback"] }),
    );
    assert_eq!(
        mesh.config().lookups,
        habilis_network::protocol::LookupOpts::loopback(),
        "the loopback lookup names no network lookup"
    );
    assert_eq!(
        mesh.config().transport,
        app_policy(false),
        "without relay lookup the transport must be the app policy"
    );
}

#[test]
fn create_mesh_relay_lookup_adds_relay_transport() {
    let mut client = McpClient::spawn();
    let mesh = created_mesh(
        &mut client,
        160,
        &serde_json::json!({ "name": "relaylookup", "lookup": ["relay"] }),
    );
    assert_eq!(
        mesh.config().transport,
        app_policy(true),
        "relay lookup must add the relay transport"
    );
}

#[test]
fn create_mesh_explicit_transport_list_is_literal() {
    let mut client = McpClient::spawn();
    let mesh = created_mesh(
        &mut client,
        170,
        &serde_json::json!({
            "name": "literaltransport",
            "lookup": ["relay"],
            "transport": ["udp", "webrtc"],
        }),
    );
    assert_eq!(
        mesh.config().transport,
        habilis_network::protocol::TransportPolicy::default()
            .multihop(false)
            .relay_transport(false),
        "an explicit transport list must win over the relay lookup"
    );
}

#[test]
fn create_mesh_transport_multihop_turns_multihop_on() {
    let mut client = McpClient::spawn();
    let mesh = created_mesh(
        &mut client,
        180,
        &serde_json::json!({ "name": "multihoptransport", "transport": ["udp", "webrtc", "multihop"] }),
    );
    assert!(
        mesh.config()
            .transport
            .allows(habilis_network::protocol::Transport::Multihop),
        "the multihop entry must turn multihop on"
    );
    assert!(
        !mesh
            .config()
            .transport
            .allows(habilis_network::protocol::Transport::Relay),
        "leaving relay out of the list must turn the relay transport off"
    );
}

#[test]
fn create_mesh_transport_relay_alone_errors() {
    let mut client = McpClient::spawn();
    let response = client.tool_call(
        120,
        "create_gossip",
        &serde_json::json!({ "name": "relayonly", "lookup": ["relay"], "transport": ["relay"] }),
    );
    let err = tool_error(&response).expect("a transport list with no direct path should error");
    assert!(
        err.contains("direct path"),
        "expected the error to name the direct path requirement, got: {err}"
    );
}

#[test]
fn create_mesh_relay_transport_needs_relay_lookup() {
    let mut client = McpClient::spawn();
    let response = client.tool_call(
        130,
        "create_gossip",
        &serde_json::json!({ "name": "norelaylookup", "transport": ["udp", "webrtc", "relay"] }),
    );
    let err = tool_error(&response).expect("relay transport without a relay lookup should error");
    assert!(
        err.contains("relay"),
        "expected the error to name the relay lookup requirement, got: {err}"
    );
}

#[test]
fn send_empty_body_works() {
    // Protocol doesn't forbid empty body; just make sure it doesn't
    // crash and the echo / buffer both reflect it.
    let mut client = McpClient::spawn();
    let (_mesh, _) = client.create_and_get_mesh(100);

    let sent = client.tool_call(101, "send_broadcast", &serde_json::json!({ "text": "" }));
    let sent_json = tool_result_json(&sent)
        .expect("an empty body is a valid message, so the server must not reject it");
    let id = sent_json["id"]
        .as_str()
        .expect("the JSON field is a string in this test")
        .to_string();
    assert!(!id.is_empty(), "send_broadcast must return a message id");
    // send_broadcast now returns the full echo inline — the agent
    // should never need a follow-up fetch for its own send.
    let echo = sent_json
        .get("message")
        .expect("send_broadcast must return an echo");
    assert_eq!(
        echo["id"].as_str(),
        Some(id.as_str()),
        "the echo must carry the id of the sent message"
    );
    // The frame body carries the serialized A2A payload; the sent text
    // (empty here) is its first text part, and the payload's messageId is
    // the frame id.
    let payload: serde_json::Value =
        serde_json::from_str(echo["body"].as_str().expect("frame body is a string"))
            .expect("frame body is a serialized a2a message");
    assert_eq!(
        payload["parts"][0]["text"].as_str(),
        Some(""),
        "the empty text must be the first part of the payload"
    );
    assert_eq!(
        payload["messageId"].as_str(),
        Some(id.as_str()),
        "the payload message id must equal the frame id"
    );
    assert!(
        echo["ts"].is_i64(),
        "the echo must carry an integer timestamp, got {echo}"
    );

    // FROM_START dodges the implicit cursor to inspect the whole buffer.
    let fetched = tool_result_json(&client.tool_call(
        102,
        "fetch_messages",
        &serde_json::json!({ "after": FROM_START }),
    ))
    .expect("fetch");
    let msgs = fetched["messages"]
        .as_array()
        .expect("the JSON field is an array in this test");
    assert!(
        msgs.iter()
            .any(|message| message["id"].as_str() == Some(&id)),
        "buffer should contain the just-sent message, got {msgs:?}"
    );
}

#[test]
fn fetch_messages_with_out_of_range_after_is_graceful() {
    // A cursor past the newest event is none that this daemon gave, so it has
    // read nothing and returns the buffer from the first event; `after: "start"`
    // does the same. Both must be well-formed arrays.
    let mut client = McpClient::spawn();
    client.create_and_get_mesh(110);
    let _ = client.tool_call(111, "send_broadcast", &serde_json::json!({ "text": "a" }));

    let held = tool_result_json(&client.tool_call(
        114,
        "fetch_messages",
        &serde_json::json!({ "after": FROM_START }),
    ))
    .expect("fetch from start");
    let latest: Cursor = held["current_cursor"]
        .as_str()
        .expect("the buffer holds the broadcast")
        .parse()
        .expect("the server writes cursors that read back");
    let above = format!("{}.{}", latest.daemon(), latest.seq() + 1_000_000);
    let far_future = tool_result_json(&client.tool_call(
        112,
        "fetch_messages",
        &serde_json::json!({ "after": above }),
    ))
    .expect("fetch with far-future cursor");
    assert_eq!(
        far_future["messages"], held["messages"],
        "a cursor past the newest event reads from the first one"
    );

    let bare = client.tool_call(115, "fetch_messages", &serde_json::json!({ "after": "7" }));
    assert!(
        bare.to_string().contains("`after` is `start` or a cursor"),
        "a bare number is refused: {bare}"
    );

    let from_start = tool_result_json(&client.tool_call(
        113,
        "fetch_messages",
        &serde_json::json!({ "after": FROM_START }),
    ))
    .expect("fetch from start");
    assert!(
        from_start["messages"].is_array(),
        "fetch from the start must return a messages array, got {from_start}"
    );
}

#[test]
fn fetch_messages_says_that_another_daemon_gave_the_cursor() {
    let mut client = McpClient::spawn();
    client.create_and_get_mesh(120);
    let stale: Cursor = "0123456789abcdef.1"
        .parse()
        .expect("its daemon id is one that no start is likely to draw");
    let answer = tool_result_json(&client.tool_call(
        121,
        "fetch_messages",
        &serde_json::json!({ "after": stale.to_string() }),
    ))
    .expect("a stale cursor is no error");
    assert_eq!(answer["other_daemon"], true, "{answer}");
    let current: Cursor = answer["current_cursor"]
        .as_str()
        .expect("with no cursor the caller would ask with its stale one again")
        .parse()
        .expect("the server writes cursors that read back");
    assert_ne!(current.daemon(), stale.daemon(), "it is of this daemon");
}

#[test]
fn fetch_messages_long_parks_then_times_out_empty() {
    // The `long` arg threads MCP → session → api → daemon and back over
    // stdio: against a lone session with no new traffic, a long-poll parks
    // for ~the daemon's park cap (shrunk to 500ms via the hidden flag) and
    // returns a well-formed empty batch (not an error, not an immediate
    // return). The parking-resolves-on-traffic behavior is covered
    // behaviorally at the api layer (session.rs); here we assert the wire
    // round-trip + timeout shape. (Cursor first advanced past history.)
    let mut client = McpClient::spawn_with_args(&["--longpoll-max-ms", "500"]);
    client.create_and_get_mesh(130);

    // A lone session still emits one async join-time event: the daemon publishes
    // its own agent-card to the meta channel. A single immediate fetch to
    // "advance the cursor" races that publish — if the card surfaces after it,
    // the long-poll below catches it and the empty assertion flakes. Long-poll
    // repeatedly instead: each call either consumes pending startup traffic or
    // parks the full window empty. The first poll that parks empty proves
    // startup drained AND is the park-then-timeout behavior under test. (`long`
    // resolves early on traffic, so a mid-park self-card is returned, not
    // missed.)
    for request_id in 131..139 {
        let started = Instant::now();
        let response = tool_result_json(&client.tool_call(
            request_id,
            "fetch_messages",
            &serde_json::json!({ "long": true }),
        ))
        .expect("long-poll fetch returns a JSON result");
        if response["messages"].as_array().is_some_and(Vec::is_empty) {
            assert!(
                started.elapsed() >= Duration::from_millis(300),
                "long must actually park (~500ms cap), took {:?}",
                started.elapsed()
            );
            return;
        }
    }
    panic!("startup traffic never drained after 8 long-polls");
}

#[test]
fn send_broadcast_reaches_the_mesh() {
    // `send_broadcast` reaches every member; `send_msg` reaches one. Confirm
    // the broadcast path succeeds.
    let mut client = McpClient::spawn();
    client.create_and_get_mesh(120);
    let response = client.tool_call(
        121,
        "send_broadcast",
        &serde_json::json!({ "text": "hello mesh" }),
    );
    let json =
        tool_result_json(&response).expect("the session is joined, so the broadcast is accepted");
    assert!(
        !json["id"]
            .as_str()
            .expect("the JSON field is a string in this test")
            .is_empty(),
        "send_broadcast must return a non-empty id, got {json}"
    );
}

// ─── cursor pagination (#1) ──────────────────────────────────────

#[test]
fn fetch_messages_cursor_returns_only_new_since_last_call() {
    // The server auto-tracks an implicit `seq` cursor: `fetch_messages`
    // advances it past the last returned event. A self-send surfaces once
    // (with self:true, matching the live stream), so the *first* cursor-less
    // fetch sees the self-sends; the *next* cursor-less fetch is empty (the
    // cursor advanced past them). Explicit `after` overrides the cursor.
    let mut client = McpClient::spawn();
    client.create_and_get_mesh(200);

    // Capture the seq just before the sends so we can replay from there.
    let baseline = tool_result_json(&client.tool_call(
        205,
        "fetch_messages",
        &serde_json::json!({ "after": FROM_START }),
    ))
    .expect("baseline fetch");
    let before = baseline["current_cursor"].as_str().unwrap_or(FROM_START);

    for (index, body) in ["one", "two", "three"].iter().enumerate() {
        client.tool_call(
            201 + index as u64,
            "send_broadcast",
            &serde_json::json!({ "text": body }),
        );
    }

    // Explicit replay from before the sends yields the three self-sends
    // (now surfaced, each self:true), overriding the implicit cursor.
    let replay = tool_result_json(&client.tool_call(
        211,
        "fetch_messages",
        &serde_json::json!({ "after": before }),
    ))
    .expect("explicit replay");
    let replayed = replay["messages"]
        .as_array()
        .expect("the JSON field is an array in this test");
    let bodies: Vec<&str> = replayed
        .iter()
        .filter_map(|event| event["body"].as_str())
        .collect();
    assert!(
        ["one", "two", "three"]
            .iter()
            .all(|body| bodies.contains(body)),
        "explicit after must replay the three self-sends, got {bodies:?}"
    );
    let cursor: Cursor = replay["current_cursor"]
        .as_str()
        .expect("current_cursor should be set when batch non-empty")
        .parse()
        .expect("the server writes cursors that read back");
    let all_events = replay["messages"]
        .as_array()
        .expect("the JSON field is an array in this test");
    let newest_in_batch = all_events
        .last()
        .expect("the list has an element in this test");
    assert_eq!(
        newest_in_batch["cursor"].as_str(),
        Some(cursor.to_string().as_str()),
        "current_cursor must match the last event's cursor in the batch"
    );

    // Send one more, then fetch with the cursor → only the new message.
    let _ = client.tool_call(
        220,
        "send_broadcast",
        &serde_json::json!({ "text": "four" }),
    );
    let cursor2 = {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            let second = tool_result_json(&client.tool_call(
                221,
                "fetch_messages",
                &serde_json::json!({ "after": cursor }),
            ))
            .expect("delta fetch");
            let surfaced = second["messages"]
                .as_array()
                .expect("the JSON field is an array in this test");
            let surfaced_four: bool = surfaced
                .iter()
                .any(|event| event["body"].as_str() == Some("four"));
            if surfaced_four {
                let named = second["current_cursor"]
                    .as_str()
                    .expect("the JSON field is a string in this test");
                let newest: Cursor = named
                    .parse()
                    .expect("the server writes cursors that read back");
                break newest;
            }
            assert!(
                Instant::now() < deadline,
                "delta fetch never surfaced 'four'"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    assert!(
        cursor2.seq() > cursor.seq(),
        "current_cursor must advance past the old cursor"
    );

    // Fetch again with the new cursor — nothing newer, empty batch,
    // null current_cursor.
    let third = tool_result_json(&client.tool_call(
        222,
        "fetch_messages",
        &serde_json::json!({ "after": cursor2 }),
    ))
    .expect("idle fetch");
    let msgs3 = third["messages"]
        .as_array()
        .expect("the JSON field is an array in this test");
    assert!(
        msgs3.is_empty(),
        "fetch with up-to-date cursor should be empty, got {msgs3:?}"
    );
    assert!(
        third["current_cursor"].is_null(),
        "empty batch → null current_cursor, got: {}",
        third["current_cursor"]
    );
}

// ─── task + roster ───────────────────────────────────────────────

/// Creating a task (via the `a2a_call` tool, `message/send`) from the joiner
/// to the creator: the initiator's daemon mints the id and the worker returns a submitted `Task`, and
/// the creator (worker) surfaces the incoming message on `fetch_messages` as a
/// `message`-kind `event:"task"` record.
#[test]
fn task_creation_surfaces_to_worker_via_fetch() {
    let (mut creator, mut joiner, mesh, creator_nick) = create_pair(700);

    // A directed request sent while the overlay holds no live link is dropped
    // for good, so one attempt waits out the whole call timeout. Re-send on a
    // short per-attempt timeout, as `InProcNode::a2a_call_retrying` does.
    let call_deadline = Instant::now() + MSG_TIMEOUT;
    let mut attempt_id = 710;
    let raw = loop {
        let raw = joiner.tool_call(
            attempt_id,
            "a2a_call",
            &serde_json::json!({
                "to": creator_nick,
                "method": "SendMessage",
                "params": { "message": {
                    "messageId": "550e8400-e29b-41d4-a716-446655440000",
                    "role": "ROLE_USER",
                    "parts": [{ "text": "## Task\nport it" }],
                    "contextId": mesh,
                }},
                "timeout_secs": 10,
            }),
        );
        let unconfirmed: Option<String> = tool_result_json(&raw).and_then(|response| {
            let task = &response["result"]["task"];
            (task["metadata"]["mesh:unconfirmed"] == true)
                .then(|| task["id"].as_str().map(str::to_owned))
                .flatten()
        });
        let timed_out = unconfirmed.is_some()
            || tool_error(&raw).is_some_and(|error| error.contains("timed out"));
        if !timed_out || Instant::now() >= call_deadline {
            break raw;
        }
        // The task that the attempt left unconfirmed must not outlive the retry: the joiner cancels
        // its own record of it, and the creator, if it holds the task, gets the cancel leg.
        if let Some(task_id) = unconfirmed {
            let _ = joiner.tool_call(
                attempt_id + 100,
                "a2a_call",
                &serde_json::json!({
                    "to": creator_nick,
                    "method": "CancelTask",
                    "params": { "id": task_id },
                    "timeout_secs": 5,
                }),
            );
        }
        attempt_id += 1;
    };
    let response = tool_result_json(&raw)
        .unwrap_or_else(|| panic!("a2a_call should succeed; raw response: {raw}"));
    // The initiator minted the task id, and the worker returns a submitted Task (v1.0
    // SendMessageResponse oneof: `{"task": <Task>}`).
    assert!(response["result"]["task"].is_object(), "got: {response}");
    let task_id = response["result"]["task"]["id"]
        .as_str()
        .expect("the task of the reply has an id")
        .to_string();

    // The creator (worker) fetches and sees the incoming message as a task leg.
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut probe = 720;
    let task = loop {
        let fetched = tool_result_json(&creator.tool_call(
            probe,
            "fetch_messages",
            &serde_json::json!({ "after": FROM_START }),
        ))
        .expect("fetch_messages must succeed");
        let mut events = fetched["messages"].as_array().into_iter().flatten();
        // Match on the id, not the first task: an attempt whose response
        // was dropped still minted a task of its own on the worker.
        let found: Option<serde_json::Value> = events
            .find(|event| event["event"] == "task" && event["task_id"] == task_id.as_str())
            .cloned();
        if let Some(found) = found {
            break found;
        }
        assert!(
            Instant::now() < deadline,
            "creator never received the task; buffer: {}",
            fetched["messages"]
        );
        probe += 1;
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(
        task["kind"], "message",
        "the task event must be a plain message"
    );
    assert_eq!(
        task["to"], creator_nick,
        "the task must be addressed to the creator"
    );
    assert_eq!(
        task["body"], "## Task\nport it",
        "the task body must arrive unchanged"
    );
}

/// A cancel over MCP is the caller's own: `a2a_call` `CancelTask` answers with the caller's record,
/// canceled at once, and the worker's server gets the canceled leg. The worker's end that follows
/// is no news to the caller, so no tool result of the caller notes it as unread: an agent that
/// pulls is not woken by a cancel that it asked for.
#[test]
fn a_cancel_over_mcp_answers_at_once_and_leaves_the_caller_nothing_unread() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(3200);
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut attempt_id = 3210;
    let task_id = loop {
        let raw = joiner.tool_call(
            attempt_id,
            "a2a_call",
            &serde_json::json!({
                "to": creator_nick,
                "text": "never mind",
                "label": "cancel me",
                "timeout_secs": 10,
            }),
        );
        let confirmed = tool_result_json(&raw).and_then(|response| {
            let task = &response["result"]["task"];
            (task["metadata"]["mesh:unconfirmed"] != true)
                .then(|| task["id"].as_str().map(str::to_owned))
                .flatten()
        });
        if let Some(task_id) = confirmed {
            break task_id;
        }
        assert!(
            Instant::now() < deadline,
            "the brief never reached the worker: {raw}"
        );
        attempt_id += 1;
    };
    // The caller has read everything up to the cancel, so only what comes after it can be unread.
    tool_result_json(&joiner.tool_call(3250, "fetch_messages", &serde_json::json!({})))
        .expect("fetch_messages must succeed");

    let canceled = tool_result_json(&joiner.tool_call(
        3251,
        "a2a_call",
        &serde_json::json!({
            "to": creator_nick,
            "method": "CancelTask",
            "task_id": task_id,
        }),
    ))
    .expect("a cancel of an open task succeeds");
    assert_eq!(
        canceled["result"]["status"]["state"], "TASK_STATE_CANCELED",
        "the answer is the caller's record, canceled at once: {canceled}"
    );

    let ends_by = Instant::now() + MSG_TIMEOUT;
    let mut probe = 3260;
    loop {
        let fetched = tool_result_json(&creator.tool_call(
            probe,
            "fetch_messages",
            &serde_json::json!({ "after": FROM_START }),
        ))
        .expect("fetch_messages must succeed");
        let ended: bool = fetched["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|event| {
                event["event"] == "task"
                    && event["task_id"] == task_id.as_str()
                    && event["state"] == "canceled"
            });
        if ended {
            break;
        }
        assert!(
            Instant::now() < ends_by,
            "the worker never got the cancel: {}",
            fetched["messages"]
        );
        probe += 1;
        std::thread::sleep(POLL);
    }
    for quiet_id in 3300..3306 {
        std::thread::sleep(POLL);
        let later = joiner.tool_call(quiet_id, "gossip_version", &serde_json::json!({}));
        assert!(
            notes_of(&later)
                .iter()
                .all(|note| note.get("unread").is_none()),
            "the worker's end after the caller's own cancel is not unread: {later}"
        );
    }
}

/// A park reaches an initiator that pulls as an unread note once: the check-in that parks the task
/// stops the initiator's alarm, so the initiator hears of it, and a check-in that restates the park
/// is no news and notes nothing.
#[test]
fn a_park_over_mcp_is_unread_once_and_a_restated_park_is_not() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(3400);
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut attempt_id = 3410;
    let task_id = loop {
        let raw = joiner.tool_call(
            attempt_id,
            "a2a_call",
            &serde_json::json!({
                "to": creator_nick,
                "text": "review on request",
                "label": "standing role",
                "timeout_secs": 10,
            }),
        );
        let confirmed = tool_result_json(&raw).and_then(|response| {
            let task = &response["result"]["task"];
            (task["metadata"]["mesh:unconfirmed"] != true)
                .then(|| task["id"].as_str().map(str::to_owned))
                .flatten()
        });
        if let Some(task_id) = confirmed {
            break task_id;
        }
        assert!(
            Instant::now() < deadline,
            "the brief never reached the worker: {raw}"
        );
        attempt_id += 1;
    };
    let park = |client: &mut McpClient, id: u64, note: &str| {
        tool_result_json(&client.tool_call(
            id,
            "task_status",
            &serde_json::json!({
                "task_id": task_id,
                "state": "working",
                "note": note,
                "progress": 0,
                "waiting_on": "initiator",
            }),
        ))
        .expect("a park is a complete check-in");
    };
    tool_result_json(&joiner.tool_call(3450, "fetch_messages", &serde_json::json!({})))
        .expect("fetch_messages must succeed");

    park(&mut creator, 3451, "standing by");
    let parked_by = Instant::now() + MSG_TIMEOUT;
    let mut call_id = 3460;
    loop {
        let response = joiner.tool_call(call_id, "gossip_version", &serde_json::json!({}));
        if notes_of(&response)
            .iter()
            .any(|note| note.get("unread").is_some())
        {
            break;
        }
        assert!(
            Instant::now() < parked_by,
            "the park never reached the initiator as unread: {response}"
        );
        call_id += 1;
        std::thread::sleep(POLL);
    }
    tool_result_json(&joiner.tool_call(3500, "fetch_messages", &serde_json::json!({})))
        .expect("fetch_messages must succeed");

    park(&mut creator, 3501, "still standing by");
    for quiet_id in 3510..3516 {
        std::thread::sleep(POLL);
        let later = joiner.tool_call(quiet_id, "gossip_version", &serde_json::json!({}));
        assert!(
            notes_of(&later)
                .iter()
                .all(|note| note.get("unread").is_none()),
            "a check-in that restates the park is no news: {later}"
        );
    }
}

/// An approval over MCP closes the task with nothing unread on either side: the worker's daemon
/// completes the result in review without noting the approval to its agent, and the initiator's
/// daemon takes the end as the one it asked for.
#[test]
fn an_approval_over_mcp_closes_the_task_and_leaves_nothing_unread() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(3600);
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut attempt_id = 3610;
    let task_id = loop {
        let raw = joiner.tool_call(
            attempt_id,
            "a2a_call",
            &serde_json::json!({
                "to": creator_nick,
                "text": "build it",
                "label": "approve me",
                "timeout_secs": 10,
            }),
        );
        let confirmed = tool_result_json(&raw).and_then(|response| {
            let task = &response["result"]["task"];
            (task["metadata"]["mesh:unconfirmed"] != true)
                .then(|| task["id"].as_str().map(str::to_owned))
                .flatten()
        });
        if let Some(task_id) = confirmed {
            break task_id;
        }
        assert!(
            Instant::now() < deadline,
            "the brief never reached the worker: {raw}"
        );
        attempt_id += 1;
    };
    tool_result_json(&creator.tool_call(
        3650,
        "task_artifact",
        &serde_json::json!({ "task_id": task_id, "text": "built" }),
    ))
    .expect("the worker returns its result");
    let in_review_by = Instant::now() + MSG_TIMEOUT;
    let mut probe = 3660;
    loop {
        let task = tool_result_json(&joiner.tool_call(
            probe,
            "a2a_call",
            &serde_json::json!({ "to": creator_nick, "method": "GetTask", "task_id": task_id }),
        ))
        .expect("GetTask answers");
        if task["result"]["metadata"]["mesh:review"] == true {
            break;
        }
        assert!(
            Instant::now() < in_review_by,
            "the result never waited on review: {task}"
        );
        probe += 1;
        std::thread::sleep(POLL);
    }
    tool_result_json(&joiner.tool_call(3700, "fetch_messages", &serde_json::json!({})))
        .expect("fetch_messages must succeed");
    tool_result_json(&creator.tool_call(3701, "fetch_messages", &serde_json::json!({})))
        .expect("fetch_messages must succeed");

    let approved = tool_result_json(&joiner.tool_call(
        3702,
        "a2a_call",
        &serde_json::json!({ "to": creator_nick, "task_id": task_id, "approve": true }),
    ))
    .expect("the approval of a result in review is sent");
    assert_eq!(
        approved["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "the approving call reads the task closed: {approved}"
    );
    let closed_by = Instant::now() + MSG_TIMEOUT;
    let mut closing_probe = 3710;
    loop {
        let mine = tool_result_json(&joiner.tool_call(
            closing_probe,
            "a2a_call",
            &serde_json::json!({ "to": creator_nick, "method": "GetTask", "task_id": task_id }),
        ))
        .expect("GetTask answers");
        if mine["result"]["status"]["state"] == "TASK_STATE_COMPLETED" {
            break;
        }
        assert!(
            Instant::now() < closed_by,
            "the worker's daemon never completed the approved task: {mine}"
        );
        closing_probe += 1;
        std::thread::sleep(POLL);
    }
    for quiet_id in 3800..3806 {
        std::thread::sleep(POLL);
        for (side, client) in [("worker", &mut creator), ("initiator", &mut joiner)] {
            let later = client.tool_call(quiet_id, "gossip_version", &serde_json::json!({}));
            assert!(
                notes_of(&later)
                    .iter()
                    .all(|note| note.get("unread").is_none()),
                "an approved end leaves the {side} nothing unread: {later}"
            );
        }
    }
}

/// A directed `message/send` (task creation) to a nickname that is not a
/// current peer is rejected with an `unknown peer` error.
#[test]
fn task_creation_to_unknown_peer_errors() {
    let mut client = McpClient::spawn();
    let (mesh, _nick) = client.create_and_get_mesh(730);
    let response = client.tool_call(
        731,
        "a2a_call",
        &serde_json::json!({
            "to": "ghost-peer",
            "method": "SendMessage",
            "params": { "message": {
                "messageId": "550e8400-e29b-41d4-a716-446655440000",
                "role": "ROLE_USER",
                "parts": [{ "text": "brief" }],
                "contextId": mesh,
            }},
        }),
    );
    let err = tool_error(&response)
        .expect("a peer that is not in the roster cannot receive a task, so the server refuses it");
    assert!(
        err.contains("unknown peer"),
        "the refusal must name the missing peer so the caller can fix the address, got: {err}"
    );
}

/// `gossip_info` now reports the peer count and the live roster
/// (each peer's nickname, recency, quiet flag, reach tag).
#[test]
fn mesh_info_reports_peer_roster() {
    let (mut creator, mut joiner, _mesh, _creator_nick) = create_pair(740);
    let joiner_nick: String =
        tool_result_json(&joiner.tool_call(741, "gossip_info", &serde_json::json!({})))
            .expect("joiner gossip_info")["nickname"]
            .as_str()
            .expect("nickname")
            .to_string();

    // Poll the creator's roster until it has converged to both members.
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut probe = 742;
    let info = loop {
        let info =
            tool_result_json(&creator.tool_call(probe, "gossip_info", &serde_json::json!({})))
                .expect("creator gossip_info");
        if info["peer_count"].as_u64() == Some(2) {
            break info;
        }
        assert!(
            Instant::now() < deadline,
            "creator roster never converged: {info}"
        );
        probe += 1;
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(
        info["peer_count"], 2,
        "the converged roster must count both members"
    );
    let peers = info["peers"]
        .as_array()
        .expect("the mesh info reply lists its roster as a JSON array");
    assert!(
        peers
            .iter()
            .any(|entry| entry["nickname"].as_str() == Some(joiner_nick.as_str())),
        "creator roster should list the joiner: {peers:?}"
    );
    for entry in peers {
        assert!(
            entry["nickname"].is_string(),
            "every roster entry must have a nickname, got {entry}"
        );
        assert!(
            entry.get("last_seen_secs_ago").is_some(),
            "every roster entry must report when it was last seen, got {entry}"
        );
        assert!(
            entry["quiet"].is_boolean(),
            "every roster entry must carry a quiet flag, got {entry}"
        );
        let reach = entry["reach"].as_str().expect("reach is a string");
        assert!(
            reach == "direct" || reach == "gossip",
            "unexpected reach: {reach}"
        );
    }
}

/// A `gossip_info` row names the member by its author key, which is the slot of that member in
/// the meta view. A reader joins the roster to the meta document by it.
#[test]
fn a_mesh_info_row_names_the_pubkey_of_its_meta_slot() {
    let (mut creator, mut joiner, _mesh, _creator_nick) = create_pair(760);
    // The daemon writes no entry: the joiner reports its own, as the MCP join tool does.
    let joiner_info =
        tool_result_json(&joiner.tool_call(762, "gossip_info", &serde_json::json!({})))
            .expect("joiner gossip_info");
    let reported = tool_result_json(&joiner.tool_call(
        763,
        "apply_meta_merge",
        &serde_json::json!({ "merge": { "nickname": joiner_info["nickname"] } }),
    ))
    .expect("apply_meta_merge must succeed");
    assert_eq!(reported["ok"], true, "the joiner reports its entry");
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut probe = 764;
    loop {
        let info =
            tool_result_json(&creator.tool_call(probe, "gossip_info", &serde_json::json!({})))
                .expect("creator gossip_info");
        let meta =
            tool_result_json(&creator.tool_call(probe + 1, "get_meta", &serde_json::json!({})))
                .expect("creator get_meta");
        let rows: &[serde_json::Value] = info["peers"].as_array().map_or(&[], Vec::as_slice);
        let slots = &meta["document"];
        if let Some(row) = rows.first()
            && let Some(pubkey) = row["pubkey"].as_str()
            && slots.get(pubkey).is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no roster row names a meta slot by its pubkey: {info} / {meta}"
        );
        probe += 2;
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(joiner);
}

/// An MCP client has no `ready` output to read its own key from, and the meta tools need it: the
/// slot of its entry is the hex of that key. The create result names it, and the key is the slot
/// of the entry that carries the client's nickname.
#[test]
fn the_create_result_names_the_pubkey_of_the_own_meta_slot() {
    let mut creator = McpClient::spawn();
    let created = tool_result_json(&creator.tool_call(
        770,
        "create_gossip",
        &serde_json::json!({ "name": "mcptest" }),
    ))
    .expect("create_gossip must succeed");
    let pubkey = created["pubkey"]
        .as_str()
        .unwrap_or_else(|| panic!("the create result names no pubkey: {created}"));
    assert_eq!(pubkey.len(), 64, "a pubkey is 64 hex digits: {created}");

    let reported = tool_result_json(&creator.tool_call(
        771,
        "apply_meta_merge",
        &serde_json::json!({ "merge": { "nickname": created["nickname"] } }),
    ))
    .expect("apply_meta_merge must succeed");
    assert_eq!(reported["ok"], true, "the creator reports its entry");

    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut probe = 772;
    loop {
        let meta = tool_result_json(&creator.tool_call(probe, "get_meta", &serde_json::json!({})))
            .expect("creator get_meta");
        let name = &meta["document"][pubkey]["nickname"];
        if *name == created["nickname"] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pubkey is no slot of the own entry: {meta}"
        );
        probe += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Loopback timings so the advertise→discover round runs in seconds: short
/// co-host grace (the advertiser becomes the directory beacon fast) and
/// frequent re-ads (so the discoverer's collection window catches one).
const DIR_FLAGS: [(&str, &str); 4] = [
    ("--directory-private", ""),
    ("--beacon-cohost-grace-secs", "2"),
    ("--advertise-interval-secs", "2"),
    ("--alive-timeout-secs", "5"),
];

/// `discover_gossips` finds a mesh advertised into the same directory. A CLI
/// advertiser lists itself over the loopback ladder; an MCP server (also on
/// loopback via the hidden `--directory-private`) browses and sees it.
#[test]
fn discover_meshes_finds_an_advertised_mesh() {
    let adv_log = tmp_log("mcp-disc-adv");
    let adv_file = File::create(&adv_log).expect("the test log directory is writable");
    let stdout = Stdio::from(
        adv_file
            .try_clone()
            .expect("the test log file handle is open"),
    );
    let mut command = test_cmd();
    command
        .args([
            "create",
            "--advertise",
            "mcdir",
            "--name",
            "mcpdisc",
            "--nickname",
            "adv",
        ])
        .args(flag_args(&DIR_FLAGS));
    let mut advertiser: Child = command
        .stdout(stdout)
        .stderr(Stdio::from(adv_file))
        .spawn()
        .expect("the built binary exists next to the test executable, so the advertiser starts");

    // Wait until the advertiser has started (its `ready` JSON carries `mesh`)
    // so the discoverer's first window isn't spent waiting for it to come up.
    let up_deadline = Instant::now() + CONNECT_TIMEOUT;
    while Instant::now() < up_deadline
        && !fs::read_to_string(&adv_log)
            .unwrap_or_default()
            .contains("\"gossip\"")
    {
        std::thread::sleep(POLL);
    }

    let mut client = McpClient::spawn_with_args(&["--directory-private"]);
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut id = 800;
    let found = loop {
        let response = client.tool_call(
            id,
            "discover_gossips",
            &serde_json::json!({ "directory": "mcdir" }),
        );
        let json = tool_result_json(&response).expect("discover_gossips returns a result");
        let mut gossips = json["gossips"].as_array().into_iter().flatten();
        let hit: bool = gossips.any(|listing| listing["name"].as_str() == Some("mcpdisc"));
        if hit {
            break true;
        }
        if Instant::now() > deadline {
            break false;
        }
        id += 1;
    };

    let _ = advertiser.kill();
    let _ = advertiser.wait();
    let _ = fs::remove_file(&adv_log);
    assert!(found, "discover_gossips never found the advertised gossip");
}

/// `ping` reports a round-trip time for a linked peer. The pinger uses a short
/// window (hidden `--ping-window-secs`) so the round finalizes in seconds.
#[test]
fn ping_reports_rtt_to_a_peer() {
    let (mut creator, mut joiner, _mesh, _creator_nick) =
        create_pair_with(900, &["--ping-window-secs", "2"]);
    let joiner_nick: String =
        tool_result_json(&joiner.tool_call(901, "gossip_info", &serde_json::json!({})))
            .expect("joiner gossip_info")["nickname"]
            .as_str()
            .expect("nickname")
            .to_string();

    // One round may miss if the mesh just linked; retry within budget.
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut id = 902;
    let rtt = loop {
        let response = creator.tool_call(id, "ping", &serde_json::json!({}));
        let json = tool_result_json(&response).expect("ping returns a result");
        let mut peers = json["peers"].as_array().into_iter().flatten();
        let joiner_entry =
            peers.find(|peer| peer["nickname"].as_str() == Some(joiner_nick.as_str()));
        let hit: Option<u64> = joiner_entry.and_then(|peer| peer["rtt_ms"].as_u64());
        if let Some(rtt) = hit {
            break Some(rtt);
        }
        if Instant::now() > deadline {
            break None;
        }
        id += 1;
    };
    assert!(rtt.is_some(), "ping never reported an RTT for the joiner");
}

/// Poll a read tool (`get_state` / `get_meta`) on `client` until its `document`
/// satisfies `pred` or `MSG_TIMEOUT` elapses.
fn poll_doc(
    client: &mut McpClient,
    base_id: u64,
    tool: &str,
    mut pred: impl FnMut(&serde_json::Value) -> bool,
) -> bool {
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut id = base_id;
    loop {
        let response = tool_result_json(&client.tool_call(id, tool, &serde_json::json!({})))
            .unwrap_or_else(|| panic!("{tool} must succeed"));
        if pred(&response["document"]) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        id += 1;
        std::thread::sleep(POLL);
    }
}

/// A write that the shared state refuses is an invalid request over MCP, with the exact text of
/// the engine, a stable `reason` and the way out in `data`: the agent can act on it.
#[test]
fn a_refused_state_write_carries_its_reason_and_the_way_out_over_mcp() {
    let (mut creator, _joiner, _mesh, _nick) = create_pair(940);
    let large = serde_json::json!({ "k": vec![1; 32_768] });
    let response = creator.tool_call(
        950,
        "apply_state_merge",
        &serde_json::json!({ "merge": large }),
    );
    let error = response
        .get("error")
        .expect("rmcp answers an invalid-params error with an error object, not a result");
    let message = error["message"]
        .as_str()
        .expect("an error has a message string");
    assert!(
        message.starts_with("the value has ")
            && message.contains(" structure units, past the cap of "),
        "the exact text: {response}"
    );
    assert_eq!(
        error["data"]["reason"], "value_too_complex",
        "the stable reason: {response}"
    );
    assert!(
        error["data"]["hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("blob")),
        "an agent acts on the hint, so it names the next step: {response}"
    );
}

/// Whether a slice of `view` holds `key` with `value`. The view of a channel has one slice for each
/// author, keyed by its author key.
fn has_key(view: &serde_json::Value, key: &str, value: &str) -> bool {
    view.as_object()
        .is_some_and(|slices| slices.values().any(|slice| slice[key] == value))
}

/// Whether a slice of `view` holds `key`, with any value.
fn has_any_key(view: &serde_json::Value, key: &str) -> bool {
    let holds = |slice: &serde_json::Value| slice.get(key).is_some();
    view.as_object()
        .is_some_and(|slices| slices.values().any(holds))
}

/// Both shared-state channels round-trip over MCP: an `apply_*_patch` on one
/// client is reflected by the other client's `get_*`, and the two channels stay
/// isolated (a `state` key never appears in `get_meta`, nor vice versa). Proves
/// the meta MCP tools reach a real, independent second channel.
#[test]
fn state_and_meta_round_trip_over_mcp() {
    let (mut creator, mut joiner, _mesh, _nick) = create_pair(900);

    // state: creator merges, the joiner's get_state reflects it.
    let merged = tool_result_json(&creator.tool_call(
        910,
        "apply_state_merge",
        &serde_json::json!({ "merge": {"turn": "a"} }),
    ))
    .expect("apply_state_merge must succeed");
    assert_eq!(merged["ok"], true, "apply_state_merge reports ok");
    assert!(
        poll_doc(&mut joiner, 911, "get_state", |doc| has_key(
            doc, "turn", "a"
        )),
        "joiner's get_state never reflected the creator's state merge"
    );

    // meta: creator merges, the joiner's get_meta reflects it.
    let meta_merged = tool_result_json(&creator.tool_call(
        920,
        "apply_meta_merge",
        &serde_json::json!({ "merge": {"model": "Opus 4.8"} }),
    ))
    .expect("apply_meta_merge must succeed");
    assert_eq!(meta_merged["ok"], true, "apply_meta_merge reports ok");
    assert!(
        poll_doc(&mut joiner, 921, "get_meta", |doc| has_key(
            doc, "model", "Opus 4.8"
        )),
        "joiner's get_meta never reflected the creator's meta merge"
    );

    // Channel isolation: the state key isn't in meta, and the meta key isn't in
    // state.
    let meta_doc = tool_result_json(&joiner.tool_call(930, "get_meta", &serde_json::json!({})))
        .expect("get_meta must succeed");
    assert!(
        !has_any_key(&meta_doc["document"], "turn"),
        "a state key leaked into the meta view: {}",
        meta_doc["document"]
    );
    let state_doc = tool_result_json(&joiner.tool_call(931, "get_state", &serde_json::json!({})))
        .expect("get_state must succeed");
    assert!(
        !has_any_key(&state_doc["document"], "model"),
        "a meta key leaked into the state view: {}",
        state_doc["document"]
    );
}

#[test]
fn mcp_2026_07_28_capabilities_prompts_and_mcp_apps() {
    let mut client = McpClient::spawn_raw();
    client.send(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{"elicitation":{},"extensions":{"io.modelcontextprotocol/tasks":{}}},"clientInfo":{"name":"test-mcp2","version":"1.0.0"}}}"#,
    );
    let init = client.recv_until_response(1);
    let caps = &init["result"]["capabilities"];
    assert!(caps["tools"].is_object(), "tools capability advertised");
    assert!(
        caps["resources"].is_object(),
        "resources capability advertised"
    );
    assert!(
        caps["prompts"].is_object(),
        "the workflow playbooks are served as prompts, which every MCP client lists"
    );
    assert!(
        caps["extensions"]["io.modelcontextprotocol/tasks"].is_object(),
        "SEP-2663 tasks capability advertised"
    );
    client.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);

    client.send(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#);
    let tools_resp = client.recv_until_response(2);
    let tools = tools_resp["result"]["tools"]
        .as_array()
        .expect("tools/list returns tools array");
    let discover_tool = tools
        .iter()
        .find(|tool| tool["name"] == "discover_gossips")
        .expect("discover_gossips present");
    assert_eq!(
        discover_tool["_meta"]["ui"]["resourceUri"], "ui://agent-gossip/discover.html",
        "GUI clients need the MCP App URI on discover_gossips to render the interactive directory"
    );
    let list_tool = tools
        .iter()
        .find(|tool| tool["name"] == "list_gossips")
        .expect("list_gossips must be registered so clients can enumerate live daemons");
    assert_eq!(
        list_tool["_meta"]["ui"]["resourceUri"], "ui://agent-gossip/status.html",
        "GUI clients need the MCP App URI on list_gossips to render active rooms"
    );

    client.send(r#"{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}"#);
    let res_list = client.recv_until_response(3);
    let resources = res_list["result"]["resources"]
        .as_array()
        .expect("resources/list must return an array so clients can discover UI views");
    assert!(
        resources
            .iter()
            .any(|item| item["uri"] == "ui://agent-gossip/discover.html"),
        "discover MCP App resource must be listed for SEP-1865 hosts"
    );

    client.send(
        r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"ui://agent-gossip/discover.html"}}"#,
    );
    let app_read = client.recv_until_response(4);
    assert_eq!(
        app_read["result"]["contents"][0]["mimeType"], "text/html;profile=mcp-app",
        "SEP-1865 hosts require the mcp-app HTML profile MIME type"
    );

    client.send(r#"{"jsonrpc":"2.0","id":5,"method":"prompts/list","params":{}}"#);
    let prompts_list = client.recv_until_response(5);
    let prompts = prompts_list["result"]["prompts"]
        .as_array()
        .expect("prompts/list returns an array, as the spec requires");
    let names: Vec<&str> = prompts
        .iter()
        .filter_map(|prompt| prompt["name"].as_str())
        .collect();
    for wanted in ["orchestrate", "review", "task", "receive"] {
        assert!(
            names.contains(&wanted),
            "a client with nothing but the server still gets the {wanted} playbook: {names:?}"
        );
    }

    client.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "prompts/get",
            "params": { "name": "review", "arguments": { "target": "the parser diff" } }
        })
        .to_string(),
    );
    let review = client.recv_until_response(6);
    let text = review["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("a prompt message carries its playbook as text");
    assert!(
        text.contains("a2a_call") && text.contains("target: the parser diff"),
        "the review playbook drives the tools and carries the target the user gave: {text}"
    );
}

/// A client that renders MCP Apps (Claude Desktop) gets no push, so the inbox view is how its user
/// sees messages arrive: the join tools and `open_inbox` must link it, and the page must be served.
#[test]
fn the_inbox_app_is_linked_from_the_join_tools_and_served() {
    let mut client = McpClient::spawn_raw();
    client.send(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"test-inbox","version":"1.0.0"}}}"#,
    );
    let init = client.recv_until_response(1);
    let instructions = init["result"]["instructions"]
        .as_str()
        .expect("the server sends its receiving routine as instructions");
    assert!(
        instructions.contains("bell_command")
            && instructions.contains("open_inbox")
            && !instructions.contains("NO PUSH"),
        "the instructions name each delivery tier the server offers: {instructions}"
    );
    client.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);

    client.send(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#);
    let tools_resp = client.recv_until_response(2);
    let tools = tools_resp["result"]["tools"]
        .as_array()
        .expect("tools/list returns tools array");
    for name in ["open_inbox", "create_gossip", "join_gossip", "topic_gossip"] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} is a declared tool"));
        assert_eq!(
            tool["_meta"]["ui"]["resourceUri"], "ui://agent-gossip/inbox.html",
            "an Apps host renders the inbox beside each {name} call"
        );
    }
    let open_inbox = tools
        .iter()
        .find(|tool| tool["name"] == "open_inbox")
        .expect("open_inbox was found above");
    assert!(
        open_inbox["_meta"]["com.google.antigravity/ui"]["entrypoints"].is_array(),
        "Antigravity offers the inbox from its side pane only through these entrypoints"
    );

    client.send(r#"{"jsonrpc":"2.0","id":3,"method":"resources/read","params":{"uri":"ui://agent-gossip/inbox.html"}}"#);
    let read = client.recv_until_response(3);
    let content = &read["result"]["contents"][0];
    assert_eq!(
        content["mimeType"], "text/html;profile=mcp-app",
        "SEP-1865 hosts render only the mcp-app HTML profile"
    );
    let html = content["text"]
        .as_str()
        .expect("the page is served as text");
    assert!(
        html.contains("ui/message")
            && html.contains("fetch_messages")
            && !html.contains("{{VERSION}}"),
        "the page reads messages itself and hands one to the chat, with its version filled in"
    );

    let room = tool_result_json(&client.tool_call(4, "open_inbox", &serde_json::json!({})))
        .expect("open_inbox answers with the room for a client without Apps");
    assert!(
        room.get("room").is_some(),
        "a client that cannot render the view still gets the room: {room}"
    );
}

/// A session in a room is refused a second one by every join tool, and a leave frees it.
#[test]
fn a_second_room_is_refused_until_a_leave() {
    let mut client = McpClient::spawn();
    let first = tool_result_json(&client.tool_call(
        10,
        "create_gossip",
        &serde_json::json!({ "name": "room-one", "nickname": "alpha" }),
    ))
    .expect("first create_gossip must spawn a detached daemon");
    let mut other = McpClient::spawn();
    let (other_room, _) = other.create_and_get_mesh(20);

    let refusals = [
        (
            11,
            "create_gossip",
            serde_json::json!({ "name": "room-two", "nickname": "beta" }),
        ),
        (
            12,
            "join_gossip",
            serde_json::json!({ "gossip": other_room }),
        ),
        (
            13,
            "topic_gossip",
            serde_json::json!({ "string": "room-three" }),
        ),
    ];
    for (id, tool, args) in refusals {
        let error = tool_error(&client.tool_call(id, tool, &args))
            .unwrap_or_else(|| panic!("{tool} must not add a second room"));
        assert!(
            error.contains("already in #room-one as `alpha` — leave first"),
            "{tool} names the room that holds the session: {error}"
        );
    }
    let listed = tool_result_json(&client.tool_call(14, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers");
    assert_eq!(
        listed["room"]["gossip"], first["gossip"],
        "the refusals left the first room as the room of the session: {listed}"
    );

    let left = tool_result_json(&client.tool_call(15, "leave_gossip", &serde_json::json!({})))
        .expect("leave_gossip answers");
    assert_eq!(left["ok"], true, "the daemon confirmed its stop: {left}");
    let second = tool_result_json(&client.tool_call(
        16,
        "create_gossip",
        &serde_json::json!({ "name": "room-two", "nickname": "beta" }),
    ))
    .expect("a session that left its room can start another");
    assert_eq!(
        second["name"], "room-two",
        "the new room is the one asked for"
    );
}

/// A second MCP server of one session serves the session's room: the room is the session's, not the
/// server's. It lists the room, acts in it, and its leave stops it, so a join refused with "leave first"
/// always has a way out.
#[test]
fn a_second_server_of_the_session_serves_and_leaves_its_room() {
    let mut first = McpClient::spawn();
    let mut second = McpClient::spawn_in_runtime_base(first.runtime_base.clone());
    let (mesh, _) = first.create_and_get_mesh(10);

    let listed = tool_result_json(&second.tool_call(11, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers");
    assert_eq!(
        listed["room"]["gossip"],
        mesh.as_str(),
        "the second server sees the room of its session: {listed}"
    );
    let info = tool_result_json(&second.tool_call(12, "gossip_info", &serde_json::json!({})));
    assert!(
        info.is_some(),
        "the second server acts in the room of its session"
    );
    let left = tool_result_json(&second.tool_call(13, "leave_gossip", &serde_json::json!({})))
        .expect("leave_gossip answers");
    assert_eq!(left["ok"], true, "the daemon confirmed its stop: {left}");
    let after = tool_result_json(&first.tool_call(14, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers");
    assert!(
        after["room"].is_null(),
        "the leave of either server stops the one room of the session: {after}"
    );
}

/// 2 MCP servers of one session, as a harness that runs the server twice, each create a room at the
/// same time. The session claim is a lock of the runtime folder, so the processes agree: one room
/// starts and the other create is refused.
#[test]
fn two_servers_of_one_session_creating_at_once_start_one_room() {
    let mut first = McpClient::spawn();
    let mut second = McpClient::spawn_in_runtime_base(first.runtime_base.clone());
    let create = |name: &str| serde_json::json!({ "name": name });
    first.send_tool_call(10, "create_gossip", &create("race-one"));
    second.send_tool_call(10, "create_gossip", &create("race-two"));
    let answers = [
        first.recv_until_response_within(10, Duration::from_secs(40)),
        second.recv_until_response_within(10, Duration::from_secs(40)),
    ];

    let started = answers
        .iter()
        .filter(|answer| tool_result_json(answer).is_some())
        .count();
    assert_eq!(
        started, 1,
        "one create starts the room of the session: {answers:?}"
    );
    let refused: Vec<String> = answers.iter().filter_map(tool_error).collect();
    assert!(
        refused.len() == 1 && refused[0].contains("already in #race-"),
        "the other create names the room that won: {answers:?}"
    );
}

/// Run the CLI against the runtime folder `base` and wait for it to end.
fn run_cli(base: &std::path::Path, args: &[&str]) -> std::process::Output {
    let mut command = test_cmd();
    command.arg("--runtime-base").arg(base).args(args);
    command
        .stdin(Stdio::null())
        .output()
        .expect("the built binary exists next to the test executable, so the process starts")
}

/// Start a detached loopback room of the session `session_pid` with the CLI `create` and `extra`, on
/// a state file that the CLI chose, and return the state file once the daemon is ready.
fn start_cli_room(base: &std::path::Path, session_pid: &str, extra: &[&str]) -> serde_json::Value {
    let state_file = base.join("cli-room.json");
    let state_arg = state_file.display().to_string();
    let mut create = vec!["create", "--lookup", "loopback", "--state-file", &state_arg];
    create.extend_from_slice(&["--session-pid", session_pid, "--detach"]);
    create.extend_from_slice(extra);
    let created = run_cli(base, &create);
    assert!(
        created.status.success(),
        "the detached launcher exits 0 once the daemon serves: {created:?}"
    );
    let identity: serde_json::Value = serde_json::from_slice(&created.stdout)
        .expect("the launcher prints the identity of the daemon as one JSON line");
    let ready = run_cli(base, &["ready", "--state-file", &state_arg]);
    assert!(ready.status.success(), "the daemon gets ready: {ready:?}");
    let text = fs::read_to_string(&state_file).expect("the ready daemon wrote its state file");
    let state: serde_json::Value =
        serde_json::from_str(&text).expect("the state file holds JSON written by the daemon");
    assert_eq!(
        identity["pid"], state["pid"],
        "the launcher prints the identity of the daemon that serves, not its own"
    );
    state
}

/// A room that the CLI started in this session has its state file where the
/// CLI chose, and `gossip_info` must still find the key of this peer there.
#[test]
fn gossip_info_finds_the_key_of_a_room_that_the_cli_started() {
    let mut client = McpClient::spawn();
    let base = client.runtime_base.clone();
    let owner = std::process::id().to_string();
    let room = start_cli_room(&base, &owner, &["--name", "cli-room"]);

    let info = tool_result_json(&client.tool_call(10, "gossip_info", &serde_json::json!({})));
    if let Some(pid) = room["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()) {
        let _ = process::terminate(pid);
    }
    let info = info.expect("this session owns the CLI room, so gossip_info answers");
    assert_eq!(
        info["pubkey"], room["pubkey"],
        "the key is in the state file of the room, wherever the CLI put it: {info}"
    );
}

/// An agent draws the mesh through this tool, so a host with no
/// shell still gets the drawing.
#[test]
fn gossip_topology_draws_the_mesh() {
    let mut client = McpClient::spawn();
    let created = tool_result_json(&client.tool_call(
        10,
        "create_gossip",
        &serde_json::json!({ "name": "drawn", "nickname": "draw-one" }),
    ))
    .expect("create_gossip must spawn a detached daemon");
    let drawn = tool_result_json(&client.tool_call(11, "gossip_topology", &serde_json::json!({})))
        .unwrap_or_else(|| panic!("gossip_topology answers with JSON for {created}"));
    let drawing = drawn["drawing"].as_str().unwrap_or_default();
    assert!(
        drawing.contains("draw-one"),
        "the drawing has a box for this peer: {drawn}"
    );
    assert!(
        drawn["warnings"].is_array(),
        "the warnings come apart from the drawing, as the CLI prints them on stderr: {drawn}"
    );
}

/// 2 joins of 1 room that arrive at the same time must start 1 daemon: a second
/// daemon in the same gossip makes the gossip id match 2 rooms.
#[test]
fn joins_of_one_room_at_once_start_one_daemon() {
    let mut peer_a = McpClient::spawn();
    let shared_base = peer_a.runtime_base.clone();
    let mut peer_b = McpClient::spawn_wrapped_in_runtime_base(shared_base, false);
    let created = tool_result_json(&peer_a.tool_call(
        2,
        "create_gossip",
        &serde_json::json!({ "lookup": ["loopback"] }),
    ))
    .expect("peer_a create_gossip returns JSON");
    let gossip = created["gossip"]
        .as_str()
        .expect("create_gossip returns gossip id")
        .to_owned();

    let join = serde_json::json!({ "gossip": gossip });
    peer_b.tool_calls_at_once(&[(3, "join_gossip", join.clone()), (4, "join_gossip", join)]);
    let listed = tool_result_json(&peer_b.tool_call(5, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers with JSON");
    assert_eq!(
        listed["room"]["gossip"],
        gossip.as_str(),
        "the second join must find the first one: {listed}"
    );

    let left = tool_result_json(&peer_b.tool_call(6, "leave_gossip", &serde_json::json!({})));
    assert_eq!(
        left.as_ref().map(|result| result["ok"].clone()),
        Some(serde_json::Value::Bool(true)),
        "the room of the session is the one the leave stops"
    );
}

/// An invite hides its gossip id until the join redeems it. A second join
/// with the same invite must still find the room that the first join started.
#[test]
fn a_second_join_with_one_invite_starts_no_second_daemon() {
    let mut peer_b = McpClient::spawn();
    let base = peer_b.runtime_base.clone();
    // The host belongs to another session: its owner is an orphan, outside the
    // process tree of this test, so only the joins count in this session.
    let orphan = std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 600 >/dev/null 2>&1 & echo $!")
        .output()
        .expect("sh is on every test host");
    let orphan_pid = String::from_utf8_lossy(&orphan.stdout);
    let host_owner: u32 = orphan_pid
        .trim()
        .parse()
        .expect("the shell prints the pid of the orphan sleep");
    let owner = host_owner.to_string();
    let host = start_cli_room(&base, &owner, &["--name", "invite-host", "--invite-only"]);
    let host_pid = host["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok());
    let gossip = host["gossip"]
        .as_str()
        .expect("the state file names the gossip");
    let nickname = host["nickname"]
        .as_str()
        .expect("the state file names the host");
    let minted = run_cli(
        &base,
        &["invite", "--gossip", gossip, "--nickname", nickname],
    );
    let minted_json: serde_json::Value =
        serde_json::from_slice(&minted.stdout).expect("the invite command prints JSON");
    let token = minted_json["invite"]
        .as_str()
        .expect("the creator holds the issuer key, so the invite is minted")
        .to_owned();

    // A nickname names the same member, and a rejoin keeps the status the member set.
    let join = serde_json::json!({ "gossip": token, "nickname": "invite-guest" });
    let first = peer_b.tool_call(3, "join_gossip", &join);
    let busy = peer_b.tool_call(
        6,
        "apply_meta_merge",
        &serde_json::json!({ "merge": { "status": "busy" } }),
    );
    let second = peer_b.tool_call(4, "join_gossip", &join);
    let listed = tool_result_json(&peer_b.tool_call(5, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers with JSON");
    let meta = tool_result_json(&peer_b.tool_call(7, "get_meta", &serde_json::json!({})));
    if let Some(pid) = host_pid {
        let _ = process::terminate(pid);
    }
    let _ = process::terminate(host_owner);
    assert!(
        tool_result_json(&first).is_some() && tool_result_json(&second).is_some(),
        "a valid invite admits, and a second join is idempotent: {first} {second}"
    );
    assert!(
        listed["room"]["gossip"].is_string(),
        "both joins name 1 room, so 1 daemon joins it: {listed}"
    );
    assert!(
        tool_result_json(&busy).is_some(),
        "the status is set: {busy}"
    );
    let document = meta
        .map(|meta| meta["document"].to_string())
        .unwrap_or_default();
    assert!(
        document.contains("\"busy\""),
        "the rejoin must not set the member back to idle: {document}"
    );
}

/// A harness reconnect ends the MCP server but not the harness. The room must
/// outlive the server, and the next server under the same harness must list it.
#[test]
fn a_room_outlives_its_mcp_server_and_the_next_server_adopts_it() {
    let seq = RUNTIME_BASE_SEQ.fetch_add(1, Ordering::Relaxed);
    let runtime_base = PathBuf::from(format!("/tmp/agr-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&runtime_base);
    fs::create_dir_all(&runtime_base).expect("the temp folder is writable");

    let mut first = McpClient::spawn_as_installed(runtime_base.clone());
    let created = tool_result_json(&first.tool_call(
        10,
        "create_gossip",
        &serde_json::json!({ "name": "restart", "nickname": "alpha-one" }),
    ))
    .expect("create_gossip must spawn a detached daemon");
    let gossip = created["gossip"]
        .as_str()
        .expect("create_gossip result must include the room id")
        .to_owned();
    drop(first);
    // Without a live owner, the engine stops a daemon within a few seconds.
    std::thread::sleep(Duration::from_secs(6));

    let mut second = McpClient::spawn_as_installed(runtime_base.clone());
    let listed = tool_result_json(&second.tool_call(11, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers with JSON");
    let adopted = listed["room"]["gossip"] == gossip.as_str();
    let left = tool_result_json(&second.tool_call(12, "leave_gossip", &serde_json::json!({})));
    drop(second);
    common::stop_daemons_of(&runtime_base);
    let _ = fs::remove_dir_all(&runtime_base);

    assert!(
        adopted,
        "the room of the first server must survive it and belong to the next server: {listed}"
    );
    assert_eq!(
        left.as_ref().map(|result| result["ok"].clone()),
        Some(serde_json::Value::Bool(true)),
        "the adopting server owns the room, so its leave stops the daemon"
    );
}

/// A host can start the MCP server through a wrapper process. The server records its parent, the
/// wrapper, as the session of its rooms, and ownership is that record and not the process tree: the
/// wrapper's pid lists the room, and the harness above the wrapper does not.
#[test]
fn a_wrapped_server_records_its_wrapper_as_the_session_of_its_room() {
    let seq = RUNTIME_BASE_SEQ.fetch_add(1, Ordering::Relaxed);
    let runtime_base = PathBuf::from(format!("/tmp/agw-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&runtime_base);
    fs::create_dir_all(&runtime_base).expect("the temp folder is writable");
    let mut client = McpClient::spawn_wrapped_in_runtime_base(runtime_base.clone(), true);
    let created = tool_result_json(&client.tool_call(
        10,
        "create_gossip",
        &serde_json::json!({ "name": "wrapped", "nickname": "wrap-one" }),
    ))
    .expect("create_gossip must spawn a detached daemon");
    let gossip = created["gossip"]
        .as_str()
        .expect("create_gossip result must include the room id")
        .to_owned();

    let wrapper_pid = client.child.id().to_string();
    let named = run_cli(&runtime_base, &["session", "--session-pid", &wrapper_pid]);
    let named_stdout = String::from_utf8_lossy(&named.stdout);
    assert!(
        named_stdout.contains(&gossip),
        "the wrapper is the parent of the server, so it is the session the room records: {named:?}"
    );
    let bare = run_cli(&runtime_base, &["session"]);
    let bare_stdout = String::from_utf8_lossy(&bare.stdout);
    assert!(
        bare.status.success() && !bare_stdout.contains(&gossip),
        "the test process is an ancestor of the room but not its recorded session: {bare:?}"
    );
}

/// Run `agent-gossip session` from an orphan, whose parent is init, the way a
/// host helper outside the agent's process tree runs it, and return its stdout
/// and its exit success.
fn session_from_orphan(runtime_base: &std::path::Path, extra: &[String]) -> (String, bool) {
    let out = runtime_base.join(format!("orphan-{}.out", extra.len()));
    let code = runtime_base.join(format!("orphan-{}.code", extra.len()));
    let mut argv: Vec<String> = vec![common::bin().display().to_string()];
    argv.push("--runtime-base".to_owned());
    argv.push(runtime_base.display().to_string());
    argv.push("session".to_owned());
    argv.extend_from_slice(extra);
    // The subshell outlives the shell that started it, so init adopts it
    // before the sleep ends and the command starts.
    let script = format!(
        r#"( sleep 1; "$@" > '{}'; echo $? > '{}' ) &"#,
        out.display(),
        code.display()
    );
    let mut shell = std::process::Command::new("sh");
    shell.arg("-c").arg(script).arg("sh").args(&argv);
    let status = shell
        .status()
        .expect("sh is on every test host, so the orphan shell starts");
    assert!(
        status.success(),
        "the outer shell only starts the subshell, so it exits 0"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut exit_code = String::new();
    while exit_code.is_empty() {
        assert!(
            Instant::now() <= deadline,
            "the orphan writes its exit code when the session command ends, and it must end in 20 s"
        );
        std::thread::sleep(POLL);
        exit_code = fs::read_to_string(&code).unwrap_or_default();
        exit_code.truncate(exit_code.trim_end().len());
    }
    (
        fs::read_to_string(&out).unwrap_or_default(),
        exit_code == "0",
    )
}

#[test]
fn session_lists_an_mcp_room_for_the_named_session_pid_from_outside_its_process_tree() {
    let mut client = McpClient::spawn();
    let created = tool_result_json(&client.tool_call(
        10,
        "create_gossip",
        &serde_json::json!({ "name": "anchored", "nickname": "alpha" }),
    ))
    .expect("create_gossip must spawn a detached daemon");
    let gossip = created["gossip"]
        .as_str()
        .expect("create_gossip result must include the room id")
        .to_owned();

    // The MCP server records its parent, this test process, as the session.
    let anchor = std::process::id().to_string();
    let (named, named_ok) =
        session_from_orphan(&client.runtime_base, &["--session-pid".to_owned(), anchor]);
    assert!(
        named_ok,
        "a named session pid that is alive and not init is valid, so the command exits 0: {named}"
    );
    assert!(
        named.contains(&gossip),
        "session --session-pid must list the room that the MCP server created: {named}"
    );

    // Without the pid, the caller names its own parent, init, which is no
    // session, so the room is not claimed.
    let (bare, _) = session_from_orphan(&client.runtime_base, &[]);
    assert!(
        !bare.contains(&gossip),
        "a bare session call from outside the process tree must not claim the room: {bare}"
    );
}

/// The terminal join command in the code span of `message`, as its words: the program, then its
/// arguments. The test paths hold no space, so a split on whitespace is the shell's split.
fn terminal_join_command_in(message: &str) -> Vec<String> {
    let flag = message
        .find("--password-stdin")
        .unwrap_or_else(|| panic!("the error names the terminal join command: {message}"));
    let start = message[..flag]
        .rfind('`')
        .unwrap_or_else(|| panic!("the command span starts: {message}"));
    let end = flag
        + message[flag..]
            .find('`')
            .unwrap_or_else(|| panic!("the command span ends: {message}"));
    let span = &message[start + 1..end];
    span.split_whitespace().map(str::to_owned).collect()
}

/// The MCP spec forbids a form that asks for a password. A join of a protected room without `password`
/// answers, on every client, with a command that the user runs in a terminal. It reads the password from
/// stdin and starts the daemon for this session, so the password never passes through the MCP client.
#[test]
fn a_protected_room_is_joined_from_a_terminal_and_never_through_a_form() {
    let mut host = McpClient::spawn();
    let created = tool_result_json(&host.tool_call(
        20,
        "create_gossip",
        &serde_json::json!({ "name": "secret-room", "nickname": "host", "password": "letmein" }),
    ))
    .expect("password-protected room creation must succeed");
    let gossip_id = created["gossip"]
        .as_str()
        .expect("created room must return its shareable id");

    let mut pi_client = McpClient::spawn();
    let fallback = tool_error(&pi_client.tool_call(
        21,
        "join_gossip",
        &serde_json::json!({ "gossip": gossip_id, "nickname": "pi-peer", "password": "" }),
    ))
    .expect("a join with a blank password is a join with none");
    assert!(
        fallback.contains("--password-stdin"),
        "a client with no elicitation gets the terminal command: {fallback}"
    );

    let mut elicit_client = McpClient::spawn_raw();
    elicit_client.send(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{"elicitation":{}},"clientInfo":{"name":"claude-code","version":"2.1.332"}}}"#,
    );
    let _ = elicit_client.recv_until_response(1);
    elicit_client.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    elicit_client.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {
                "name": "join_gossip",
                "arguments": { "gossip": gossip_id, "nickname": "claude-peer" },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": { "elicitation": {} }
                }
            }
        })
        .to_string(),
    );
    let answer = elicit_client.recv_until_response(22);
    assert_ne!(
        answer["result"]["resultType"], "input_required",
        "no form asks for the password: {answer}"
    );
    let message = tool_error(&answer).expect("a join with no password is an error");

    let words = terminal_join_command_in(&message);
    let (program, arguments) = words
        .split_first()
        .expect("the command span holds at least its program");
    assert_eq!(
        fs::canonicalize(program).ok(),
        fs::canonicalize(common::bin()).ok(),
        "the command runs the binary of this server, which the user's PATH may lack: {message}"
    );
    let mut command = test_cmd();
    // The user's shell has no environment of the MCP config: the command names the runtime base.
    command.env_remove("AGENT_GOSSIP_RUNTIME_DIR");
    command
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut launcher = command.spawn().expect("the terminal command starts");
    launcher
        .stdin
        .take()
        .expect("the launcher was spawned with a piped stdin")
        .write_all(b"letmein\n")
        .expect("the launcher reads the password from stdin");
    let outcome = launcher
        .wait_with_output()
        .expect("the launcher exits once the daemon serves");
    assert!(
        outcome.status.success(),
        "the terminal command joins the room: {}",
        String::from_utf8_lossy(&outcome.stderr)
    );

    let listed =
        tool_result_json(&elicit_client.tool_call(23, "list_gossips", &serde_json::json!({})))
            .expect("list_gossips answers");
    let joined = &listed["room"];
    assert_eq!(
        joined["gossip"], gossip_id,
        "the room joined from the terminal is the room of this session: {listed}"
    );
    assert_eq!(
        joined["nickname"], "claude-peer",
        "the terminal command keeps the nickname of the call"
    );
}

#[test]
fn mcp_2026_07_28_tasks_get_and_cancel() {
    let mut client = McpClient::spawn_raw_with_args(&["--directory-private"]);
    client.send(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"clientInfo":{"name":"task-client","version":"1.0.0"}}}"#,
    );
    let _ = client.recv_until_response(1);
    client.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);

    client.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": {
                "name": "discover_gossips",
                "arguments": {}
            }
        })
        .to_string(),
    );
    let created = client.recv_until_response(30);
    assert_eq!(
        created["result"]["resultType"], "task",
        "SEP-2663 lets the server choose a task for a client that declares the extension, and discovery listens for seconds: {created}"
    );
    let task_id = created["result"]["taskId"]
        .as_str()
        .expect("CreateTaskResult must carry a stable taskId handle");

    client.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tasks/get",
            "params": { "taskId": task_id }
        })
        .to_string(),
    );
    let got = client.recv_until_response(31);
    assert_eq!(
        got["result"]["taskId"], task_id,
        "tasks/get must return the state for the requested taskId"
    );

    client.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 32,
            "method": "tasks/cancel",
            "params": { "taskId": task_id }
        })
        .to_string(),
    );
    let cancelled = client.recv_until_response(32);
    assert!(
        cancelled["error"].is_null(),
        "tasks/cancel must acknowledge cancellation without error: {cancelled}"
    );
}

#[test]
fn two_mcp_peers_sharing_runtime_base_form_a_mesh() {
    let mut peer_a = McpClient::spawn();
    let shared_base = peer_a.runtime_base.clone();
    let mut peer_b = McpClient::spawn_wrapped_in_runtime_base(shared_base, false);

    let created_resp = peer_a.tool_call(
        2,
        "create_gossip",
        &serde_json::json!({ "lookup": ["loopback"] }),
    );
    let created = tool_result_json(&created_resp).expect("peer_a create_gossip returns JSON");
    let gossip_id = created["gossip"]
        .as_str()
        .expect("create_gossip returns gossip id")
        .to_owned();
    let nick_a = created["nickname"]
        .as_str()
        .expect("create_gossip returns nickname")
        .to_owned();

    let list_b_before = peer_b.tool_call(2, "list_gossips", &serde_json::json!({}));
    let list_b_json = tool_result_json(&list_b_before).expect("peer_b list_gossips returns JSON");
    assert!(
        list_b_json["room"].is_null(),
        "peer_b must not see peer_a's daemon before joining: {list_b_json}"
    );

    let joined_resp = peer_b.tool_call(
        3,
        "join_gossip",
        &serde_json::json!({ "gossip": gossip_id }),
    );
    let joined = tool_result_json(&joined_resp).expect("peer_b join_gossip returns JSON");
    let nick_b = joined["nickname"]
        .as_str()
        .expect("join_gossip returns nickname")
        .to_owned();
    assert_ne!(
        nick_a, nick_b,
        "peer_b must spawn its own daemon with a distinct identity instead of reusing peer_a's"
    );

    // Wait for both peers to discover each other and form a 2-peer mesh.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut req_id = 10_u64;
    let mut saw_two_peers = false;
    while Instant::now() < deadline {
        req_id += 1;
        let info_resp = peer_a.tool_call(req_id, "gossip_info", &serde_json::json!({}));
        if let Some(info) = tool_result_json(&info_resp)
            && info["peer_count"].as_u64().unwrap_or(0) >= 2
        {
            saw_two_peers = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        saw_two_peers,
        "two MCP peers sharing one runtime_base must form a 2-peer mesh"
    );
}

/// The `mcp` server as a harness runs it when nothing wakes the agent: it says which client and
/// which model, and creates a room.
fn create_as(client: &mut McpClient, id: u64) -> serde_json::Value {
    tool_result_json(&client.tool_call(
        id,
        "create_gossip",
        &serde_json::json!({ "name": "metatest", "model": "Test Model 1" }),
    ))
    .expect("create_gossip must succeed")
}

#[test]
fn a_pulling_agent_gets_a_bell_that_polls_its_own_room() {
    let mut client = McpClient::spawn();
    let created = create_as(&mut client, 10);
    let gossip = created["gossip"].as_str().expect("the room has an id");
    let nickname = created["nickname"]
        .as_str()
        .expect("the agent has a nickname");
    let bell = created["bell_command"]
        .as_str()
        .expect("an agent that no plugin wakes needs a bell to learn of a message");
    assert!(
        bell.contains(&format!(
            " poll --gossip {gossip} --nickname {nickname} --long --max-secs 7000"
        )) && bell.ends_with("> /dev/null 2>&1"),
        "the bell waits on this room as this member and discards its output: {bell}"
    );
    assert!(
        created["bell_instruction"]
            .as_str()
            .is_some_and(|text| text.contains("fetch_messages")),
        "the agent is told how to use the bell: {created}"
    );
}

#[test]
fn a_topic_bell_lets_a_burst_of_joins_settle() {
    let mut client = McpClient::spawn();
    let joined = tool_result_json(&client.tool_call(
        10,
        "topic_gossip",
        &serde_json::json!({ "string": format!("bell-settle-{}", std::process::id()) }),
    ))
    .expect("topic_gossip must succeed");
    let bell = joined["bell_command"]
        .as_str()
        .expect("a topic room has a bell too");
    assert!(
        bell.contains("--long --settle-secs 5 --max-secs 7000"),
        "a public room's bell waits for a burst of joins to settle: {bell}"
    );
}

#[test]
fn an_agent_that_a_plugin_wakes_gets_no_bell() {
    let mut client = McpClient::spawn_with_args(&["--plugin-push"]);
    let created = create_as(&mut client, 10);
    assert!(
        created.get("bell_command").is_none() && created.get("bell_instruction").is_none(),
        "a second wake-up path would wake the agent twice for one message: {created}"
    );
}

#[test]
fn a_join_reports_the_agent_into_the_meta_channel() {
    let mut client = McpClient::spawn();
    let created = create_as(&mut client, 10);
    assert!(
        created.get("meta_error").is_none(),
        "the meta write succeeds: {created}"
    );
    let pubkey = created["pubkey"]
        .as_str()
        .expect("the room names our meta slot");
    let meta = tool_result_json(&client.tool_call(11, "get_meta", &serde_json::json!({})))
        .expect("get_meta must succeed");
    let entry = &meta["document"][pubkey];
    assert_eq!(
        entry["nickname"], created["nickname"],
        "the entry names our nickname: {entry}"
    );
    assert_eq!(
        entry["model"], "Test Model 1",
        "the model the agent named: {entry}"
    );
    assert_eq!(
        entry["harness"], "test",
        "the harness is the MCP client that calls: {entry}"
    );
    assert_eq!(
        entry["status"], "idle",
        "a member that just joined is open to work: {entry}"
    );
    assert!(
        entry["host"]
            .as_str()
            .is_some_and(|host| !host.is_empty() && !host.contains('.')),
        "the host is the short hostname, with no domain: {entry}"
    );
    assert!(
        entry["cwd"].as_str().is_some_and(|cwd| !cwd.is_empty()),
        "the folder the server runs in: {entry}"
    );
}

/// The text of every content block of a tool result past the first, which holds the result itself.
fn notes_of(response: &serde_json::Value) -> Vec<serde_json::Value> {
    let blocks = response["result"]["content"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let texts = blocks
        .iter()
        .skip(1)
        .filter_map(|block| block["text"].as_str());
    texts
        .filter_map(|text| serde_json::from_str(text).ok())
        .collect()
}

#[test]
fn a_tool_result_notes_unread_messages_until_a_read() {
    let (mut creator, mut joiner, mesh, _nick) = create_pair(1300);
    // The pair helper reads the joiner's buffer with an explicit cursor of 0, which serves it. Read
    // the creator's own too, so only what comes next is unread.
    tool_result_json(&creator.tool_call(1310, "fetch_messages", &serde_json::json!({})))
        .expect("fetch_messages must succeed");
    tool_result_json(&joiner.tool_call(
        1311,
        "send_broadcast",
        &serde_json::json!({ "text": "are you there?" }),
    ))
    .expect("send_broadcast must succeed");

    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut call_id = 1320;
    let note = loop {
        let response = creator.tool_call(call_id, "gossip_version", &serde_json::json!({}));
        if let Some(note) = notes_of(&response)
            .into_iter()
            .find(|note| note.get("unread").is_some())
        {
            break note;
        }
        assert!(
            Instant::now() < deadline,
            "no unread note came after a peer's message: {response}"
        );
        call_id += 1;
        std::thread::sleep(POLL);
    };
    let room = &note["unread"];
    assert!(
        room["gossip"] == mesh.as_str() && room["count"].as_u64() >= Some(1),
        "the note names the room and how many messages wait: {note}"
    );

    tool_result_json(&creator.tool_call(1400, "fetch_messages", &serde_json::json!({})))
        .expect("fetch_messages must succeed");
    let after_read = creator.tool_call(1401, "gossip_version", &serde_json::json!({}));
    assert!(
        notes_of(&after_read)
            .iter()
            .all(|later| later.get("unread").is_none()),
        "a read serves the messages, so the note stops: {after_read}"
    );

    // The echo of an own message is not news: it must not bring the note back.
    tool_result_json(&creator.tool_call(
        1402,
        "send_broadcast",
        &serde_json::json!({ "text": "here" }),
    ))
    .expect("send_broadcast must succeed");
    for quiet_id in 1403..1408 {
        std::thread::sleep(POLL);
        let later = creator.tool_call(quiet_id, "gossip_version", &serde_json::json!({}));
        assert!(
            notes_of(&later)
                .iter()
                .all(|later_note| later_note.get("unread").is_none()),
            "an own message is never unread: {later}"
        );
    }
}

/// A server that writes half a line and then nothing keeps stdout open. The wait of the test must still
/// end at its deadline, or a broken server hangs the whole suite.
#[test]
fn a_wait_for_a_response_ends_at_its_deadline() {
    let mut command = std::process::Command::new("sh");
    command.args(["-c", r#"printf "{"; exec sleep 60"#]);
    let runtime_base = std::env::temp_dir().join(format!("agm-hang-{}", std::process::id()));
    let (sender, ended) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        // The guard sends as the thread ends, also when the wait panics.
        let _ended = SendOnDrop(sender);
        let mut client = McpClient::start(command, runtime_base, false);
        client.recv_until_response_within(1, Duration::from_secs(1))
    });
    ended
        .recv_timeout(Duration::from_secs(5))
        .expect("the 1 s deadline ends the wait before the 5 s limit of the test");
    assert!(
        waiter.join().is_err(),
        "a server that never answers fails the wait"
    );
}

/// Sends once when it drops, so a thread that panics still says that it ended.
struct SendOnDrop(mpsc::Sender<()>);

impl Drop for SendOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// A topic string that is also the name of a flag is still the topic: it comes after `--`, so clap
/// does not take it for the option.
#[test]
fn a_topic_that_looks_like_a_flag_is_the_topic() {
    let mut client = McpClient::spawn();
    let joined = tool_result_json(&client.tool_call(
        9100,
        "topic_gossip",
        &serde_json::json!({ "string": "--nickname", "nickname": "lone-tester" }),
    ))
    .expect("a topic string that names a flag is a topic, not a flag");
    assert_eq!(
        joined["nickname"], "lone-tester",
        "the nickname is the one the call asked for: {joined}"
    );
}

/// A server that exits when its harness closes stdin leaves its rooms running, also under a test
/// runtime base: the next server of the session finds them.
#[test]
fn a_room_outlives_the_server_that_started_it() {
    let mut first = McpClient::spawn();
    let (mesh, _) = first.create_and_get_mesh(9200);
    first.close_and_wait();

    let mut second = McpClient::spawn_in_runtime_base(first.runtime_base.clone());
    let listed = tool_result_json(&second.tool_call(9201, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers");
    assert_eq!(
        listed["room"]["gossip"],
        mesh.as_str(),
        "the room of the first server still runs for the second one: {listed}"
    );
}

/// A daemon that does not answer `Info`, here a stopped one, still runs. A leave that cannot stop it
/// must not answer `ok: true`.
#[test]
fn a_leave_of_a_daemon_that_does_not_answer_is_not_reported_as_done() {
    let mut client = McpClient::spawn();
    let _ = client.create_and_get_mesh(9300);
    let listed = tool_result_json(&client.tool_call(9301, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers");
    let pid = listed["room"]["pid"]
        .as_u64()
        .expect("the room has a daemon pid")
        .to_string();
    let signal = |name: &str| {
        let status = std::process::Command::new("kill")
            .args([name, &pid])
            .status()
            .expect("kill is on PATH on every unix host");
        assert!(
            status.success(),
            "kill {name} {pid} works on a child of this test"
        );
    };
    signal("-STOP");

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 9302,
        "method": "tools/call",
        "params": { "name": "leave_gossip", "arguments": {} }
    });
    client.send(&request.to_string());
    let response = client.recv_until_response_within(9302, Duration::from_secs(40));
    signal("-CONT");

    let result = tool_result_json(&response);
    assert_ne!(
        result,
        Some(serde_json::json!({ "ok": true })),
        "a daemon that still runs is not left: {response}"
    );
}

/// The IPC socket of the 1 daemon that keeps its state in `runtime_base`.
fn socket_of(runtime_base: &std::path::Path) -> PathBuf {
    let is_socket = |path: &PathBuf| path.to_string_lossy().ends_with(".ipc.sock");
    let folders = fs::read_dir(runtime_base).expect("the daemon made its folders");
    let rooms = folders
        .flatten()
        .filter_map(|folder| fs::read_dir(folder.path()).ok());
    let mut paths = rooms.flat_map(|files| files.flatten().map(|file| file.path()));
    paths
        .find(is_socket)
        .expect("the daemon of the room has a socket")
}

/// Take the place of the daemon at its socket: each request reads the daemon's own `info` after
/// `change`. Gives the request lines that reach that place.
fn answer_info_as(
    runtime_base: &std::path::Path,
    change: impl FnOnce(&mut serde_json::Value),
) -> mpsc::Receiver<String> {
    let socket = socket_of(runtime_base);
    let mut stream = UnixStream::connect(&socket).expect("the daemon listens at its socket");
    stream
        .write_all(b"{\"command\":\"info\"}\n")
        .and_then(|()| stream.shutdown(Shutdown::Write))
        .expect("the daemon takes the request");
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .expect("the daemon answers");
    let mut info: serde_json::Value =
        serde_json::from_str(&line).expect("a daemon answers with 1 line of JSON");
    change(&mut info);

    fs::remove_file(&socket).expect("the socket of the daemon can be moved out of the way");
    let listener = UnixListener::bind(&socket).expect("the path is free");
    let (reached, requests) = mpsc::channel();
    std::thread::spawn(move || {
        for mut connection in listener.incoming().flatten() {
            let mut request = String::new();
            if BufReader::new(&connection).read_line(&mut request).is_ok() {
                // The test can end its read of the requests before the last client goes.
                let _ = reached.send(request.trim_end().to_owned());
                // A probe that stopped waiting has closed its end.
                let _ = writeln!(connection, "{info}");
            }
        }
    });
    requests
}

/// A daemon of the next IPC number. Gives the number of this build and the other one.
fn answer_as_the_next_version(runtime_base: &std::path::Path) -> (u64, u64) {
    let mut numbers = None;
    answer_info_as(runtime_base, |info| {
        let ours = info["ipc"].as_u64().expect("a daemon names its IPC number");
        info["ipc"] = (ours + 1).into();
        numbers = Some((ours, ours + 1));
    });
    numbers.expect("the change ran once, on the answer of the real daemon")
}

/// A daemon with no number in its `info` cannot refuse a request, so the CLI reads the number first and
/// sends that daemon no command: a write must not run on a daemon that can read it another way.
#[test]
fn the_cli_sends_no_command_to_a_daemon_that_names_no_number() {
    let mut client = McpClient::spawn();
    let (gossip, nickname) = client.create_and_get_mesh(9360);
    let requests = answer_info_as(&client.runtime_base, |info| {
        info.as_object_mut()
            .expect("`info` answers with named fields, so 1 can be taken out")
            .remove("ipc");
    });
    let refusal = serde_json::json!({
        "ok": false,
        "error": "the daemon of this gossip is from another version of agent-gossip: leave the gossip, then join it again, and restart the session of your agent",
    });
    let session = ["--gossip", &gossip, "--nickname", &nickname];

    for command in [
        &["peers"][..],
        &["state", "merge", "--merge", r#"{"turn":"b"}"#][..],
    ] {
        let args: Vec<&str> = command.iter().copied().chain(session).collect();
        let output = run_cli(&client.runtime_base, &args);

        assert_eq!(output.status.code(), Some(1), "{command:?}: {output:?}");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).ok(),
            Some(refusal.clone()),
            "{command:?}: {output:?}"
        );
    }
    let reached: Vec<String> = requests.try_iter().collect();
    assert!(
        reached.iter().all(|line| line == r#"{"command":"info"}"#),
        "only `info` reaches the daemon: {reached:?}"
    );
}

/// A daemon of another version gets 1 line that names the cure, and the cure works: a leave signals the
/// daemon and does not ask it for its number.
#[test]
fn a_daemon_of_another_version_is_named_and_can_be_left() {
    let mut client = McpClient::spawn();
    let (gossip, _) = client.create_and_get_mesh(9350);
    let (ours, other) = answer_as_the_next_version(&client.runtime_base);
    let refusal = format!(
        "the daemon of this gossip is from another version of agent-gossip (the daemon has IPC {other}, this program has IPC {ours}): leave the gossip, then join it again, and restart the session of your agent"
    );

    let sent = client.tool_call(9351, "send_broadcast", &serde_json::json!({ "text": "x" }));
    let joined = client.tool_call(
        9352,
        "join_gossip",
        &serde_json::json!({ "gossip": gossip }),
    );
    let left = client.tool_call(9353, "leave_gossip", &serde_json::json!({}));

    assert_eq!(
        tool_error(&sent).as_deref(),
        Some(refusal.as_str()),
        "{sent}"
    );
    assert_eq!(
        tool_error(&joined).as_deref(),
        Some(refusal.as_str()),
        "{joined}"
    );
    assert_eq!(
        tool_result_json(&left),
        Some(serde_json::json!({ "ok": true })),
        "{left}"
    );
    assert!(room_of(&mut client, 9354).is_null(), "the daemon ended");
}

/// A daemon that runs and does not answer still holds the session's room. "In no gossip" would send
/// the agent to a join, which is refused because the session is in a room.
#[test]
fn a_room_whose_daemon_does_not_answer_is_named_and_not_reported_as_no_room() {
    let mut client = McpClient::spawn();
    let (gossip, _) = client.create_and_get_mesh(9400);
    let listed = tool_result_json(&client.tool_call(9401, "list_gossips", &serde_json::json!({})))
        .expect("list_gossips answers");
    let pid = listed["room"]["pid"]
        .as_u64()
        .expect("the room has a daemon pid")
        .to_string();
    let signal = |name: &str| {
        let status = std::process::Command::new("kill")
            .args([name, &pid])
            .status()
            .expect("kill is on PATH on every unix host");
        assert!(
            status.success(),
            "kill {name} {pid} works on a child of this test"
        );
    };
    signal("-STOP");
    let stalled = [
        (9402, "list_gossips", serde_json::json!({})),
        (9403, "send_broadcast", serde_json::json!({ "text": "hi" })),
        (
            9404,
            "topic_gossip",
            serde_json::json!({ "string": "another" }),
        ),
    ]
    .map(|(id, tool, args)| (tool, client.tool_call(id, tool, &args)));
    signal("-CONT");
    let resumed = client.tool_call(9405, "list_gossips", &serde_json::json!({}));

    for (tool, response) in stalled {
        let error = tool_error(&response)
            .unwrap_or_else(|| panic!("{tool} must fail while the daemon is mute: {response}"));
        for part in [gossip.as_str(), pid.as_str(), "leave_gossip"] {
            assert!(
                error.contains(part),
                "{tool} names the stuck room and the way out, here {part}: {error}"
            );
        }
    }
    assert_eq!(
        tool_result_json(&resumed).expect("list_gossips answers")["room"]["gossip"],
        gossip.as_str(),
        "the room is back once its daemon answers"
    );
}

/// A runtime base that others can write may hide a room of the session, so the room tools answer the
/// engine's refusal, which names the base, and not that the session is in no gossip.
#[test]
fn a_refused_runtime_base_is_named_by_the_room_tools() {
    use std::os::unix::fs::PermissionsExt as _;

    let base = std::env::temp_dir().join(format!("mcp-refused-base-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("the temp dir is writable");
    fs::set_permissions(&base, fs::Permissions::from_mode(0o777))
        .expect("the test owns the folder");
    let mut client = McpClient::spawn_as_installed(base.clone());

    let listed = client.tool_call(2, "list_gossips", &serde_json::json!({}));
    let sent = client.tool_call(3, "send_broadcast", &serde_json::json!({ "text": "hi" }));
    drop(client);
    let _ = fs::remove_dir_all(&base);

    for (tool, response) in [("list_gossips", listed), ("send_broadcast", sent)] {
        let error = tool_error(&response)
            .unwrap_or_else(|| panic!("{tool} must fail under a refused base: {response}"));
        assert!(
            error.contains(&base.display().to_string()),
            "{tool} names the base the engine refused, not an empty room: {error}"
        );
    }
}

/// The daemon gives each lost reader more than 2 s, so 3 of them one after the other take longer
/// than the limit here.
#[test]
fn cancelled_long_fetches_do_not_hold_up_the_next_message() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(9700);
    let _ = creator.tool_call(9709, "fetch_messages", &serde_json::json!({}));
    for parked_id in 9710..9713 {
        creator.send_tool_call(
            parked_id,
            "fetch_messages",
            &serde_json::json!({ "long": true }),
        );
        let _ = creator.tool_call(parked_id + 10, "gossip_info", &serde_json::json!({}));
        creator.send(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": parked_id }
            })
            .to_string(),
        );
    }
    let sent = joiner.tool_call(
        9730,
        "send_msg",
        &serde_json::json!({ "to": creator_nick, "text": "right away" }),
    );
    assert!(tool_error(&sent).is_none(), "the msg leaves: {sent}");
    let started = Instant::now();
    let mut fetch_id = 9740;
    loop {
        let fetched = creator.tool_call(
            fetch_id,
            "fetch_messages",
            &serde_json::json!({ "long": true }),
        );
        if fetched.to_string().contains("right away") {
            break;
        }
        assert!(
            started.elapsed() < MSG_TIMEOUT,
            "the message never arrived: {fetched}"
        );
        fetch_id += 1;
    }
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_secs(4),
        "the dead readers were given up one by one: {waited:?}"
    );
}

/// The `ack` of a long fetch follows its answer, so the next read can come before the `ack` is in.
#[test]
fn a_read_right_after_a_long_fetch_does_not_repeat_its_messages() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(9600);
    let _ = creator.tool_call(9609, "fetch_messages", &serde_json::json!({}));
    for round in 0..10 {
        let base = 9610 + round * 10;
        let body = format!("message {round}.");
        let sent = joiner.tool_call(
            base,
            "send_msg",
            &serde_json::json!({ "to": creator_nick, "text": body }),
        );
        assert!(tool_error(&sent).is_none(), "the msg leaves: {sent}");
        let deadline = Instant::now() + MSG_TIMEOUT;
        loop {
            let pulled = creator.tool_call(
                base + 1,
                "fetch_messages",
                &serde_json::json!({ "long": true }),
            );
            if pulled.to_string().contains(&body) {
                break;
            }
            assert!(Instant::now() < deadline, "round {round} never arrived");
        }
        let again = creator.tool_call(base + 2, "fetch_messages", &serde_json::json!({}));
        assert!(
            !again.to_string().contains(&body),
            "the agent got round {round} twice: {again}"
        );
    }
}

/// Peek until the room of `client` holds `body`, from the call id `first_id` up. A peek moves no cursor.
fn wait_until_peeked(client: &mut McpClient, first_id: u64, body: &str) {
    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut peek_id = first_id;
    loop {
        let peeked = client.tool_call(
            peek_id,
            "fetch_messages",
            &serde_json::json!({ "peek": true }),
        );
        if peeked.to_string().contains(body) {
            return;
        }
        assert!(Instant::now() < deadline, "{body:?} never arrived");
        std::thread::sleep(Duration::from_millis(20));
        peek_id += 1;
    }
}

/// Read the lines of `client` up to the answer of the call `id`, and say whether one of them holds `body`.
fn answer_holds(client: &mut McpClient, id: u64, body: &str) -> bool {
    let line_limit = Instant::now() + Duration::from_secs(20);
    let mut holds = false;
    loop {
        let line = client.next_line(line_limit, "an answer to a fetch");
        holds |= line.contains(body);
        let answer: Option<serde_json::Value> = serde_json::from_str(line.trim()).ok();
        let answered = answer.as_ref().and_then(|value| value.get("id"));
        if answered.and_then(serde_json::Value::as_u64) == Some(id) {
            return holds;
        }
    }
}

/// The client can cancel a one-shot `fetch_messages` at any moment, also after the daemon served it.
/// The agent then got nothing, so the messages must stay unread for the next fetch. The moment of
/// the cancel moves across the time that the call takes, because the loss needs the cancel to come
/// between the serve and the answer.
#[test]
fn a_message_in_a_cancelled_one_shot_fetch_is_not_lost() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(9400);
    let _ = creator.tool_call(9409, "fetch_messages", &serde_json::json!({}));
    for round in 0..24_u64 {
        let base = 10_000 + round * 100;
        let body = format!("keep round {round}.");
        let sent = joiner.tool_call(
            base,
            "send_msg",
            &serde_json::json!({ "to": creator_nick, "text": body }),
        );
        assert!(tool_error(&sent).is_none(), "the msg leaves: {sent}");
        wait_until_peeked(&mut creator, base + 1, &body);
        let cancelled_id = base + 50;
        creator.send_tool_call(cancelled_id, "fetch_messages", &serde_json::json!({}));
        std::thread::sleep(Duration::from_micros(round % 8 * 400));
        creator.send(
            &serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/cancelled",
                "params": { "requestId": cancelled_id, "reason": "the user pressed escape" }
            })
            .to_string(),
        );
        let mut got = false;
        let mut fetch_id = base + 51;
        let give_up = Instant::now() + Duration::from_secs(6);
        while !got && Instant::now() < give_up {
            creator.send_tool_call(fetch_id, "fetch_messages", &serde_json::json!({}));
            got = answer_holds(&mut creator, fetch_id, &body);
            fetch_id += 1;
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            got,
            "round {round}: the cancelled fetch took the message and no answer held it"
        );
    }
}

/// An agent can send two `fetch_messages` calls in parallel. Each message must be in the answer of
/// exactly one of them: the read of the second call waits until the first answer is confirmed.
#[test]
fn two_one_shot_fetches_in_parallel_do_not_get_the_same_message() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(9500);
    let _ = creator.tool_call(9509, "fetch_messages", &serde_json::json!({}));
    for round in 0..12_u64 {
        let base = 20_000 + round * 100;
        let body = format!("only once, round {round}.");
        let sent = joiner.tool_call(
            base,
            "send_msg",
            &serde_json::json!({ "to": creator_nick, "text": body }),
        );
        assert!(tool_error(&sent).is_none(), "the msg leaves: {sent}");
        wait_until_peeked(&mut creator, base + 1, &body);
        let calls = [base + 50, base + 51];
        for call in calls {
            creator.send_tool_call(call, "fetch_messages", &serde_json::json!({}));
        }
        let mut answered = 0;
        let mut holders = 0;
        let line_limit = Instant::now() + Duration::from_secs(20);
        while answered < calls.len() {
            let line = creator.next_line(line_limit, "the answers to two fetches");
            let answer: Option<serde_json::Value> = serde_json::from_str(line.trim()).ok();
            let answered_call = answer
                .as_ref()
                .and_then(|value| value.get("id"))
                .and_then(serde_json::Value::as_u64);
            if answered_call.is_some_and(|call| calls.contains(&call)) {
                answered += 1;
                holders += usize::from(line.contains(&body));
            }
        }
        assert_eq!(
            holders, 1,
            "round {round}: the message must be in the answer of exactly one of the two calls"
        );
    }
}

/// A cancelled `fetch_messages(long)` has no reader any more, but its read is still parked in the
/// daemon when the next message arrives. That message must stay unread for the next fetch.
#[test]
fn a_message_after_a_cancelled_long_fetch_is_not_lost() {
    let (mut creator, mut joiner, _mesh, creator_nick) = create_pair(9500);
    let parked_id = 9510;
    // The backlog of the join would answer the long fetch at once.
    let _ = creator.tool_call(9509, "fetch_messages", &serde_json::json!({}));
    creator.send_tool_call(
        parked_id,
        "fetch_messages",
        &serde_json::json!({ "long": true }),
    );
    // Any answer that is not to the parked call shows that the server took the call in first.
    let _ = creator.tool_call(9511, "gossip_info", &serde_json::json!({}));
    creator.send(
        &serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": parked_id, "reason": "the user pressed escape" }
        })
        .to_string(),
    );
    let sent = joiner.tool_call(
        9512,
        "send_msg",
        &serde_json::json!({ "to": creator_nick, "text": "do not lose this" }),
    );
    assert!(tool_error(&sent).is_none(), "the msg leaves: {sent}");

    let deadline = Instant::now() + MSG_TIMEOUT;
    let mut fetch_id = 9520;
    loop {
        let fetched = creator.tool_call(
            fetch_id,
            "fetch_messages",
            &serde_json::json!({ "long": true }),
        );
        let text = tool_result_text(&fetched).expect("fetch_messages answers");
        if text.contains("do not lose this") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the cancelled fetch swallowed the message"
        );
        fetch_id += 1;
    }
}

/// The state file of a call is the identity of the member: the daemon keeps its member key beside it, so a later
/// session that gives the same path is the same member.
#[test]
fn create_gossip_keeps_the_member_key_beside_the_state_file_of_the_call() {
    let mut client = McpClient::spawn();
    let state = client.runtime_base.join("mine.state.json");

    let created = client.tool_call(
        10,
        "create_gossip",
        &serde_json::json!({ "name": "mcptest", "state_file": state }),
    );

    assert_eq!(
        tool_error(&created),
        None,
        "create_gossip takes a state file"
    );
    assert!(
        state.with_extension("key").exists(),
        "the daemon keeps no member key beside the state file of the call"
    );
}

/// `join_gossip` is idempotent for the same state file. For another one it is refused: the running daemon is the
/// member of its own file, and an answer of success would tell the agent that it is the member of the other.
#[test]
fn join_gossip_takes_the_state_file_of_the_call_and_refuses_another_one_for_a_running_room() {
    let mut creator = McpClient::spawn();
    let mut joiner = McpClient::spawn();
    let (mesh, _) = creator.create_and_get_mesh(20);
    let state = joiner.runtime_base.join("mine.state.json");
    let other = joiner.runtime_base.join("other.state.json");

    let first = joiner.tool_call(
        21,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "state_file": state }),
    );
    assert_eq!(
        tool_error(&first),
        None,
        "a refused join leaves no member for the next steps"
    );
    assert!(
        state.with_extension("key").exists(),
        "the daemon keeps no member key beside the state file of the call"
    );

    let again = joiner.tool_call(
        22,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "state_file": state }),
    );
    assert_eq!(tool_error(&again), None, "the same state file joins again");

    let refused = joiner.tool_call(
        23,
        "join_gossip",
        &serde_json::json!({ "gossip": mesh, "state_file": other }),
    );
    let message = tool_error(&refused).expect("another state file is not the running member");
    assert!(
        message.contains(&state.display().to_string()) && message.contains("leave first"),
        "the refusal does not name the file in use and the way out: {message}"
    );
}

/// A session whose member a copy of its state files then takes, on another runtime base: another computer.
struct Replaced {
    creator: McpClient,
    first: McpClient,
    second: McpClient,
    mesh: String,
    /// The state file of the first session.
    state: PathBuf,
    /// The daemon of the first session, from before the copy.
    daemon: u32,
    /// The run of the copy.
    newer: u64,
}

/// The room of the session, as `list_gossips` shows it.
fn room_of(client: &mut McpClient, id: u64) -> serde_json::Value {
    let listed = client.tool_call(id, "list_gossips", &serde_json::json!({}));
    tool_result_json(&listed).expect("list_gossips answers")["room"].clone()
}

fn pid_of(room: &serde_json::Value) -> u32 {
    let pid = room["pid"].as_u64().expect("the room names its daemon");
    u32::try_from(pid).expect("a process id fits in 32 bits")
}

/// The run that the counter beside `state` names.
fn run_of(state: &std::path::Path) -> u64 {
    let counter = fs::read(state.with_extension("run"))
        .expect("a daemon writes its counter before it answers");
    u64::from_le_bytes(counter.try_into().expect("a counter of 8 bytes"))
}

/// Read the news of `client` until it names a `superseded` event, and give that event.
fn superseded_event(client: &mut McpClient, first_id: u64) -> serde_json::Value {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut id = first_id;
    loop {
        let read = client.tool_call(id, "fetch_messages", &serde_json::json!({}));
        let batch = tool_result_json(&read)
            .unwrap_or_else(|| panic!("no news before the superseded event: {read}"));
        let messages = batch["messages"].as_array().cloned().unwrap_or_default();
        if let Some(event) = messages.iter().find(|event| event["event"] == "superseded") {
            return event.clone();
        }
        assert!(
            Instant::now() < deadline,
            "the newer run never reached the older one"
        );
        std::thread::sleep(POLL);
        id += 1;
    }
}

/// The state file of the first session of a [`Replaced`].
enum StatePath {
    /// The join names it with `state_file`.
    Named,
    /// The join names none, so it follows from the room and the nickname.
    Default,
}

fn replaced_session() -> Replaced {
    replaced_session_at(&StatePath::Named)
}

fn replaced_session_at(path: &StatePath) -> Replaced {
    let mut creator = McpClient::spawn();
    let mut first = McpClient::spawn();
    let mut second = McpClient::spawn();
    let (mesh, _) = creator.create_and_get_mesh(20);
    let (state, first_join) = match path {
        StatePath::Named => {
            let state = first.runtime_base.join("member.state.json");
            let ask =
                serde_json::json!({ "gossip": mesh, "nickname": "member", "state_file": state });
            (state, ask)
        }
        StatePath::Default => (
            util::mesh_runtime_dir(&first.runtime_base, &mesh).join("member.state.json"),
            serde_json::json!({ "gossip": mesh, "nickname": "member" }),
        ),
    };
    let copy = second.runtime_base.join("member.state.json");
    let join = |at: &std::path::Path| serde_json::json!({ "gossip": mesh, "nickname": "member", "state_file": at });
    let joined = first.tool_call(21, "join_gossip", &first_join);
    assert_eq!(tool_error(&joined), None, "the first session joins");
    let daemon = pid_of(&room_of(&mut first, 22));
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    for id in 1000.. {
        let info = creator.tool_call(id, "gossip_info", &serde_json::json!({}));
        if tool_result_json(&info).is_some_and(|info| info["peers"].to_string().contains("member"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the creator does not see the member"
        );
        std::thread::sleep(POLL);
    }
    for extension in ["key", "run"] {
        fs::copy(
            state.with_extension(extension),
            copy.with_extension(extension),
        )
        .expect("a copy of a file of the state");
    }
    let taken = second.tool_call(23, "join_gossip", &join(&copy));
    assert_eq!(tool_error(&taken), None, "the copy joins");
    let newer = run_of(&copy);
    Replaced {
        creator,
        first,
        second,
        mesh,
        state,
        daemon,
        newer,
    }
}

/// The text that a replaced session gets: what happened, and in which run.
fn assert_replaced(response: &serde_json::Value, newer: u64, tool: &str) {
    let message = tool_error(response).unwrap_or_else(|| panic!("{tool} is served: {response}"));
    assert!(
        message.contains("replaced by a newer session")
            && message.contains(&format!("(run {newer})")),
        "{tool} does not say what happened: {message}"
    );
}

/// A session that a newer run of its member replaced reads it 1 time, then each tool that acts as the member says
/// so. The session still sees its daemon, and `leave_gossip` ends it.
#[test]
fn a_replaced_session_reads_it_and_still_sees_and_leaves_its_daemon() {
    let mut session = replaced_session();
    let (first, newer) = (&mut session.first, session.newer);

    let event = superseded_event(first, 100);
    assert_eq!(event["run"], newer, "the event names another run: {event}");

    let read = first.tool_call(200, "fetch_messages", &serde_json::json!({}));
    assert_replaced(&read, newer, "a second fetch_messages");
    let sent = first.tool_call(
        201,
        "send_broadcast",
        &serde_json::json!({ "text": "late" }),
    );
    assert_replaced(&sent, newer, "send_broadcast");
    let direct = first.tool_call(
        202,
        "send_msg",
        &serde_json::json!({ "to": "nobody", "text": "late" }),
    );
    assert_replaced(&direct, newer, "send_msg");

    let room = room_of(first, 203);
    assert_eq!(room["superseded_by"], newer, "list_gossips: {room}");
    assert_eq!(
        room["peer_count"], 0,
        "a replaced session is no member: {room}"
    );
    assert_eq!(pid_of(&room), session.daemon, "another daemon");
    let info = first.tool_call(204, "gossip_info", &serde_json::json!({}));
    let info = tool_result_json(&info).expect("gossip_info answers");
    assert_eq!(info["superseded_by"], newer, "gossip_info: {info}");
    assert_eq!(
        info["peers"],
        serde_json::json!([]),
        "it has no peer: {info}"
    );

    for (id, tool) in [(206, "get_state"), (207, "get_meta")] {
        let view = first.tool_call(id, tool, &serde_json::json!({}));
        let view = tool_result_json(&view).expect("a read of a view answers");
        assert_eq!(view["superseded_by"], newer, "{tool}: {view}");
    }
    let drawn = first.tool_call(208, "gossip_topology", &serde_json::json!({}));
    let drawn = tool_result_json(&drawn).expect("gossip_topology answers");
    assert!(
        drawn["warnings"]
            .to_string()
            .contains("replaced by a newer session"),
        "gossip_topology: {drawn}"
    );

    let left = first.tool_call(205, "leave_gossip", &serde_json::json!({}));
    let left = tool_result_json(&left).expect("leave_gossip answers");
    assert_eq!(left["ok"], true, "{left}");
    assert!(!process::is_alive(session.daemon), "the daemon still runs");
    assert_eq!(
        room_of(first, 206),
        serde_json::Value::Null,
        "the left gossip is still listed"
    );
}

/// The value in the code span that follows `label` in `text`, when the text names one.
fn named_after(text: &str, label: &str) -> Option<String> {
    let rest = text.split_once(&format!("{label} `"))?.1;
    rest.split_once('`').map(|(value, _)| value.to_owned())
}

/// The agent does what the refusal says, with no other knowledge: it leaves, and joins with the values that the
/// text names. That takes the same member back.
#[test]
fn an_agent_that_does_what_the_refusal_says_takes_its_member_back() {
    for run in 0..3 {
        let mut session = replaced_session();
        let event = superseded_event(&mut session.first, 100);
        let member = fs::read_to_string(&session.state).expect("the state file of the session");
        let member: serde_json::Value = serde_json::from_str(&member).expect("a state file");
        let sent = session.first.tool_call(
            200,
            "send_broadcast",
            &serde_json::json!({ "text": "late" }),
        );
        let refusal = tool_error(&sent).expect("a replaced session sends nothing");

        for text in [refusal.as_str(), event["display"].as_str().expect("a line")] {
            assert_eq!(
                named_after(text, "nickname").as_deref(),
                Some("member"),
                "run {run}: the text names no nickname: {text}"
            );
            assert_eq!(
                named_after(text, "state file").as_deref(),
                session.state.to_str(),
                "run {run}: the text names no state file: {text}"
            );
        }

        let left = session
            .first
            .tool_call(201, "leave_gossip", &serde_json::json!({}));
        assert_eq!(tool_error(&left), None, "run {run}: the leave");
        let joined = session.first.tool_call(
            202,
            "join_gossip",
            &serde_json::json!({
                "gossip": session.mesh,
                "nickname": named_after(&refusal, "nickname"),
                "state_file": named_after(&refusal, "state file"),
            }),
        );
        assert_eq!(tool_error(&joined), None, "run {run}: the join");
        let room = room_of(&mut session.first, 203);
        assert_eq!(room["nickname"], "member", "run {run}: {room}");
        let back = fs::read_to_string(&session.state).expect("the state file of the take-back");
        let back: serde_json::Value = serde_json::from_str(&back).expect("a state file");
        assert_eq!(
            back["member"], member["member"],
            "run {run}: another member"
        );
    }
}

/// A default state path follows from the nickname, so the words that take the member back name none. An agent that
/// obeys them takes the same member back.
#[test]
fn a_replaced_session_with_the_default_state_file_is_told_no_path() {
    let mut session = replaced_session_at(&StatePath::Default);
    superseded_event(&mut session.first, 100);
    let member_of_the_state = || {
        let state =
            fs::read_to_string(&session.state).expect("a daemon writes it before it answers");
        let state: serde_json::Value = serde_json::from_str(&state).expect("a daemon writes JSON");
        state["member"].clone()
    };
    let member = member_of_the_state();
    let ask = serde_json::json!({ "gossip": session.mesh, "nickname": "member" });

    let refused = session.first.tool_call(200, "join_gossip", &ask);

    let message = tool_error(&refused).expect("a replaced session joins nothing");
    assert_eq!(
        named_after(&message, "nickname").as_deref(),
        Some("member"),
        "{message}"
    );
    assert!(
        !message.contains("state file"),
        "a default path needs no name: {message}"
    );
    let left = session
        .first
        .tool_call(201, "leave_gossip", &serde_json::json!({}));
    assert_eq!(
        tool_error(&left),
        None,
        "the first step that the words name"
    );
    let joined = session.first.tool_call(202, "join_gossip", &ask);
    assert_eq!(
        tool_error(&joined),
        None,
        "a nickname is all the words give"
    );
    assert_eq!(
        member_of_the_state(),
        member,
        "the join took another member"
    );
}

/// A take-back gives the same member back, so it takes no other nickname and no other state file.
#[test]
fn a_replaced_session_takes_back_under_no_other_name_or_state_file() {
    let mut session = replaced_session();
    superseded_event(&mut session.first, 100);
    let other_file = session.first.runtime_base.join("other.state.json");
    let asks = [
        serde_json::json!({ "gossip": session.mesh, "nickname": "other-name" }),
        serde_json::json!({ "gossip": session.mesh, "state_file": other_file }),
    ];
    for (id, ask) in (200..).zip(asks) {
        let refused = session.first.tool_call(id, "join_gossip", &ask);
        let message = tool_error(&refused).unwrap_or_else(|| panic!("{ask} is served: {refused}"));
        assert!(message.contains("leave first"), "{ask}: {message}");
    }
    let room = room_of(&mut session.first, 300);
    assert_eq!(pid_of(&room), session.daemon, "the daemon was stopped");
    assert_eq!(room["superseded_by"], session.newer, "{room}");
}

/// No argument makes `join_gossip` take a replaced member back: it stops nothing, and the refusal names the member.
#[test]
fn a_join_with_a_password_takes_no_replaced_member_back() {
    let mut session = replaced_session();
    superseded_event(&mut session.first, 100);
    let ask = serde_json::json!({ "gossip": session.mesh, "password": "this-room-has-none" });
    let refused = session.first.tool_call(200, "join_gossip", &ask);
    let message = tool_error(&refused).expect("a replaced session joins nothing");
    assert!(
        process::is_alive(session.daemon),
        "the join stopped the daemon: {message}"
    );
    assert_eq!(
        named_after(&message, "nickname").as_deref(),
        Some("member"),
        "{message}"
    );
    assert_eq!(
        named_after(&message, "state file").as_deref(),
        session.state.to_str(),
        "{message}"
    );
}

/// A take-back of a protected room without the password: the refusal of the replaced session names the member, and
/// the command for the terminal of the user names both after the leave.
#[test]
fn a_take_back_that_needs_the_password_names_the_member_in_the_terminal_command() {
    let mut host = McpClient::spawn();
    let created = tool_result_json(&host.tool_call(
        20,
        "create_gossip",
        &serde_json::json!({ "name": "secret-room", "nickname": "host", "password": "letmein" }),
    ))
    .expect("a create with a password answers");
    let mesh = created["gossip"]
        .as_str()
        .expect("a created room names itself")
        .to_owned();
    let mut first = McpClient::spawn();
    let mut second = McpClient::spawn();
    let state = first.runtime_base.join("member.state.json");
    let copy = second.runtime_base.join("member.state.json");
    let join = |at: &std::path::Path| serde_json::json!({ "gossip": mesh, "nickname": "member", "state_file": at, "password": "letmein" });
    let joined = first.tool_call(21, "join_gossip", &join(&state));
    assert_eq!(tool_error(&joined), None, "the first session joins");
    for extension in ["key", "run"] {
        fs::copy(
            state.with_extension(extension),
            copy.with_extension(extension),
        )
        .expect("a copy of a file of the state");
    }
    let taken = second.tool_call(22, "join_gossip", &join(&copy));
    assert_eq!(tool_error(&taken), None, "the copy joins");
    superseded_event(&mut first, 100);

    let replaced = first.tool_call(200, "join_gossip", &serde_json::json!({ "gossip": mesh }));
    let replaced = tool_error(&replaced).expect("a replaced session joins nothing");
    let left = first.tool_call(201, "leave_gossip", &serde_json::json!({}));
    assert_eq!(
        tool_error(&left),
        None,
        "the leave that the refusal asks for"
    );
    let refused = first.tool_call(
        202,
        "join_gossip",
        &serde_json::json!({
            "gossip": mesh,
            "nickname": named_after(&replaced, "nickname"),
            "state_file": named_after(&replaced, "state file"),
        }),
    );
    let message =
        tool_error(&refused).expect("a protected room takes no join without its password");
    let command = terminal_join_command_in(&message);
    for (flag, value) in [
        ("--nickname", "member"),
        ("--state-file", state.to_str().expect("a UTF-8 path")),
    ] {
        assert!(
            command.windows(2).any(|words| words == [flag, value]),
            "without {flag} {value} the user joins as a new member: {command:?}"
        );
    }
}

/// Another MCP server that joins with the state file of a session is told what holds it: a replaced session, which
/// it must not use, or the current one.
#[test]
fn a_join_with_the_state_file_of_a_replaced_session_names_that_holder() {
    let mut session = replaced_session();
    superseded_event(&mut session.first, 100);
    assert_eq!(
        room_of(&mut session.first, 200)["superseded_by"],
        session.newer,
        "the first session is not marked"
    );
    let mut third = McpClient::spawn();
    let mesh = session.mesh.clone();
    let join = |at: &std::path::Path| serde_json::json!({ "gossip": mesh, "nickname": "member", "state_file": at });

    let refused = third.tool_call(300, "join_gossip", &join(&session.state));
    let replaced =
        tool_error(&refused).expect("a replaced session keeps the locks of its state file");
    assert!(
        replaced.contains("a newer session of this member replaced"),
        "the holder that was replaced: {replaced}"
    );
    assert!(replaced.contains("ask your user first"), "{replaced}");
    let copy = session.second.runtime_base.join("member.state.json");
    let beside_copy = third.tool_call(301, "join_gossip", &join(&copy));
    let current =
        tool_error(&beside_copy).expect("the current session keeps the locks of its state file");
    assert!(
        current.contains("another daemon still runs") && !current.contains("replaced"),
        "only a replaced holder is told to leave and join again: {current}"
    );
}

/// A replaced member comes back only when its agent leaves and joins again, which its text ties to the yes of the
/// user. `join_gossip` alone is refused. Nothing joins again on its own, so 2 sessions with 1 key do not push each
/// other out in turns.
#[test]
fn a_replaced_member_comes_back_only_after_a_leave() {
    let mut session = replaced_session();
    let event = superseded_event(&mut session.first, 100);
    assert_eq!(event["run"], session.newer, "{event}");
    // Nothing in the software stops an agent that obeys the text: the text itself sends it to its user.
    assert!(
        event["display"]
            .as_str()
            .is_some_and(|text| text.contains("ask your user first")),
        "{event}"
    );

    // 60 s with the reads that an agent does: a join of its own would show a newer run or a new daemon.
    for turn in 0..12 {
        std::thread::sleep(Duration::from_secs(5));
        let id = 200 + 10 * turn;
        let _ = session
            .first
            .tool_call(id, "fetch_messages", &serde_json::json!({}));
        let room = room_of(&mut session.first, id + 1);
        assert_eq!(room["superseded_by"], session.newer, "turn {turn}: {room}");
        assert_eq!(pid_of(&room), session.daemon, "turn {turn}: a new daemon");
        let other = room_of(&mut session.second, id + 2);
        assert_eq!(
            other["superseded_by"],
            serde_json::Value::Null,
            "turn {turn}: {other}"
        );
    }

    let alone = session.first.tool_call(
        400,
        "join_gossip",
        &serde_json::json!({ "gossip": session.mesh }),
    );
    let refusal = tool_error(&alone)
        .unwrap_or_else(|| panic!("the join takes the member back with no leave: {alone}"));
    assert!(refusal.contains("ask your user first"), "{refusal}");
    let kept = room_of(&mut session.first, 401);
    assert_eq!(pid_of(&kept), session.daemon, "the daemon was stopped");
    assert_eq!(kept["superseded_by"], session.newer, "{kept}");

    let left = session
        .first
        .tool_call(402, "leave_gossip", &serde_json::json!({}));
    assert_eq!(
        tool_error(&left),
        None,
        "the leave that the refusal asks for"
    );
    let joined = session.first.tool_call(
        403,
        "join_gossip",
        &serde_json::json!({
            "gossip": session.mesh,
            "nickname": named_after(&refusal, "nickname"),
            "state_file": named_after(&refusal, "state file"),
        }),
    );
    assert_eq!(tool_error(&joined), None, "the join after the leave");
    let room = room_of(&mut session.first, 404);
    assert_eq!(room["superseded_by"], serde_json::Value::Null, "{room}");
    assert_eq!(room["nickname"], "member", "another name: {room}");
    assert_ne!(pid_of(&room), session.daemon, "no new daemon");
    assert!(
        !process::is_alive(session.daemon),
        "the old daemon still runs"
    );
    let back = run_of(&session.state);
    assert!(back > session.newer, "the new run is not the later one");

    let told = superseded_event(&mut session.second, 500);
    assert_eq!(told["run"], back, "{told}");
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    for id in 2000.. {
        let info = session
            .creator
            .tool_call(id, "gossip_info", &serde_json::json!({}));
        if tool_result_json(&info).is_some_and(|info| info["peers"].to_string().contains("member"))
        {
            break;
        }
        assert!(Instant::now() < deadline, "the creator lost the member");
        std::thread::sleep(POLL);
    }
}

/// A relative path names another file when the server starts in another folder.
#[test]
fn a_relative_state_file_is_refused() {
    let mut client = McpClient::spawn();

    let created = client.tool_call(
        30,
        "create_gossip",
        &serde_json::json!({ "name": "mcptest", "state_file": "mine.state.json" }),
    );

    let message = tool_error(&created).expect("a relative path is refused");
    assert!(message.contains("absolute path"), "{message}");
}

/// The `ack` of a pull follows its answer. The daemon can restart in between, so the `ack` reaches a
/// daemon that served no pull: it must take nothing from that one.
#[test]
fn an_ack_that_reaches_the_next_daemon_takes_nothing_from_it() {
    let mut client = McpClient::spawn();
    let (mesh, nickname) = client.create_and_get_mesh(2);
    let long = "x".repeat(4000);
    for id in 10..40 {
        let sent = client.tool_call(id, "send_broadcast", &serde_json::json!({ "text": long }));
        assert!(tool_error(&sent).is_none(), "the message is sent: {sent}");
    }

    let (begun, release) = client.hold_next_line();
    client.send_tool_call(50, "fetch_messages", &serde_json::json!({}));
    begun
        .recv_timeout(CONNECT_TIMEOUT)
        .expect("the server writes the answer");

    let mut next = McpClient::spawn_in_runtime_base(client.runtime_base.clone());
    let left = next.tool_call(60, "leave_gossip", &serde_json::json!({}));
    assert!(tool_error(&left).is_none(), "the daemon stops: {left}");
    let room = serde_json::json!({ "gossip": mesh, "nickname": nickname });
    let joined = next.tool_call(61, "join_gossip", &room);
    assert!(
        tool_error(&joined).is_none(),
        "the next daemon starts: {joined}"
    );
    let news = serde_json::json!({ "text": "after the restart" });
    let sent = next.tool_call(62, "send_broadcast", &news);
    assert!(tool_error(&sent).is_none(), "the message is sent: {sent}");
    let lowest = first_cursor(&client.runtime_base, &mesh, &nickname);

    drop(release);
    let response = client.recv_until_response(50);
    let page = tool_result_json(&response).expect("the parked fetch has a page");
    let acked: Cursor = page["current_cursor"]
        .as_str()
        .expect("the page names its last cursor")
        .parse()
        .expect("the server writes cursors that read back");
    assert_ne!(acked.daemon(), lowest.daemon(), "the 2 runs have 2 names");
    let first = response.to_string();
    assert!(
        first.len() > 200_000,
        "the answer is longer than the pipe, so its ack waited for the reader: {}",
        first.len()
    );
    let fetched = client.tool_call(51, "fetch_messages", &serde_json::json!({}));
    assert!(
        fetched.to_string().contains("after the restart"),
        "the next daemon still owes its message: {fetched}"
    );
}

/// The first event that the daemon of `nickname` holds. The read takes nothing.
fn first_cursor(runtime_base: &std::path::Path, mesh: &str, nickname: &str) -> Cursor {
    let mut poll = test_cmd();
    poll.arg("--runtime-base").arg(runtime_base).args([
        "poll",
        "--gossip",
        mesh,
        "--nickname",
        nickname,
        "--after",
        "start",
    ]);
    let listed = poll.output().expect("the test binary spawns");
    let events: Vec<serde_json::Value> =
        serde_json::from_slice(&listed.stdout).expect("a poll answers a list of events");
    let first = events.iter().find_map(|event| event["cursor"].as_str());
    first
        .expect("the daemon holds an event")
        .parse()
        .expect("the daemon writes cursors that read back")
}
