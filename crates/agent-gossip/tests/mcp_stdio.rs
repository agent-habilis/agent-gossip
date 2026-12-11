//! Integration tests: `agent-gossip mcp` over stdio.
//!
//! Spawns the binary, pipes in JSON-RPC, asserts the server's
//! responses. These are the reliability guarantees we make at the
//! MCP surface.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use agent_gossip_test_fixtures as common;
use common::{CONNECT_TIMEOUT, MSG_TIMEOUT, POLL, flag_args, test_cmd, tmp_log};

/// The before-anything seq cursor. Passing `0` as `after` returns the full
/// buffered log and, being an *explicit* override, never advances the
/// session's implicit cursor — the only way tests can inspect every event
/// without disturbing cursor state.
const FROM_START: u64 = 0;

/// Wrapper that spawns the binary, streams a conversation, and
/// collects responses keyed by id. Tests drive it synchronously.
struct McpClient {
    child: Child,
    stdin: ChildStdin,
    /// The stdout lines of the server. A thread reads them, so a wait for a line can time out.
    lines: mpsc::Receiver<String>,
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
        let mut command = test_cmd();
        command.arg("mcp").args(extra);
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
        let (line_tx, lines) = mpsc::channel();
        std::thread::spawn(move || forward_lines(stdout, &line_tx));
        McpClient {
            child,
            stdin,
            lines,
        }
    }

    /// Spawn the MCP server with extra `mcp`-subcommand flags (e.g. the hidden
    /// `--directory-private` so the directory path runs on the loopback ladder).
    fn spawn_with_args(extra: &[&str]) -> Self {
        let mut client = Self::spawn_raw_with_args(extra);
        // Complete the MCP handshake once so tests only worry about
        // tool-call shapes.
        client.send(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"0.0.1"}}}"#,
        );
        let _ = client.recv_until_response(1);
        client.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        client
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").expect("write stdin");
    }

    /// The next stdout line of the server. Panics at `deadline`, or when the server closes stdout.
    fn next_line(&mut self, deadline: Instant, awaited: &str) -> String {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.lines.recv_timeout(left) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("timed out waiting for {awaited}"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("server closed stdout while awaiting {awaited}")
            }
        }
    }

    /// Wait (bounded) for a JSON-RPC response with the given id.
    /// Returns the parsed value. Intermediate notifications are
    /// skipped.
    fn recv_until_response(&mut self, id: u64) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let line = self.next_line(deadline, &format!("the response id={id}"));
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

    /// Wait for the responses to two requests that are in flight at the same time. The server
    /// can answer them in either order.
    fn recv_both_responses(
        &mut self,
        first: u64,
        second: u64,
    ) -> (serde_json::Value, serde_json::Value) {
        let mut answers: [Option<serde_json::Value>; 2] = [None, None];
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let [Some(one), Some(other)] = &answers {
                return (one.clone(), other.clone());
            }
            let line = self.next_line(
                deadline,
                &format!("the responses id={first} and id={second}"),
            );
            let Ok(parsed) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            let id = parsed.get("id").and_then(serde_json::Value::as_u64);
            if id == Some(first) {
                answers[0] = Some(parsed);
            } else if id == Some(second) {
                answers[1] = Some(parsed);
            }
        }
    }

    /// Simple tool call: send and return the matching response,
    /// skipping any notifications that arrive in the meantime. A
    /// `create_gossip` that names no lookup and no advertise stays on loopback,
    /// because the default lookup reaches the public network.
    fn tool_call(&mut self, id: u64, name: &str, args: &serde_json::Value) -> serde_json::Value {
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
        self.recv_until_response(id)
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

/// Send each stdout line of the server to `lines`, until the server or the receiver closes.
fn forward_lines(stdout: std::process::ChildStdout, lines: &mpsc::Sender<String>) {
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if lines.send(line).is_err() {
            return;
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        // All `tool_call`s are synchronous (send + read), so there
        // is nothing to wait for. Kill the child unconditionally
        // and reap it. Don't assert — we're in a Drop.
        let _ = self.child.kill();
        let _ = self.child.wait();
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
            serde_json::json!({ "state": "completed", "waiting_on_user": true }),
            "waiting_on_user needs the state working",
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

/// A complete check-in, with its progress and the waiting flag, passes the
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
            "waiting_on_user": true,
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
    // The server's `instructions` is the MCP-half of the old generic skill:
    // a capable client surfaces it at handshake, so MCP needs no skill.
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
        &serde_json::json!({ "name": "twice1" }),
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
    let err = tool_error(&second).expect("second create_gossip should error, but got success");
    assert!(
        err.contains("already in gossip"),
        "expected 'already in gossip' error, got: {err}"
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
        &serde_json::json!({ "name": "transp2p", "lookup": ["relay"], "transport": ["udp", "webrtc", "gossip"] }),
    ))
    .expect("create without relay should succeed");
    let _ = client.tool_call(111, "leave_gossip", &serde_json::json!({}));

    let relayed = tool_result_json(&client.tool_call(
        112,
        "create_gossip",
        &serde_json::json!({ "name": "transrelay", "lookup": ["relay"], "transport": ["udp", "webrtc", "gossip", "relay"] }),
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
            "transport": ["udp", "webrtc", "gossip"],
        }),
    );
    assert_eq!(
        mesh.config().transport,
        habilis_network::protocol::TransportPolicy::default()
            .multihop(false)
            .gossip(true)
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
            .allows(habilis_network::protocol::Transport::Gossip),
        "leaving gossip out of the list must turn gossip off"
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
    // A cursor past the newest seq (nothing newer) returns an empty batch
    // without crashing; `after: 0` returns the whole buffer. Both must be
    // well-formed arrays.
    let mut client = McpClient::spawn();
    client.create_and_get_mesh(110);
    let _ = client.tool_call(111, "send_broadcast", &serde_json::json!({ "text": "a" }));

    let far_future = tool_result_json(&client.tool_call(
        112,
        "fetch_messages",
        &serde_json::json!({ "after": 1_000_000_u64 }),
    ))
    .expect("fetch with far-future cursor");
    assert!(
        far_future["messages"].as_array().is_some_and(Vec::is_empty),
        "a cursor past the newest seq returns an empty batch"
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

/// A lone session whose start traffic is read, so that the next long fetch parks for the whole
/// window (6 s here).
fn client_with_a_drained_session(base_id: u64) -> McpClient {
    let mut client =
        McpClient::spawn_with_args(&["--longpoll-max-ms", "6000", "--ping-window-secs", "2"]);
    client.create_and_get_mesh(base_id);
    // The daemon publishes its own agent card a moment after the create.
    std::thread::sleep(Duration::from_secs(2));
    client.tool_call(base_id + 1, "fetch_messages", &serde_json::json!({}));
    client
}

fn send_long_fetch(client: &mut McpClient, id: u64) {
    let long = serde_json::json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": "fetch_messages", "arguments": { "long": true } }
    });
    client.send(&long.to_string());
    // Give the server time to park the fetch before the next call arrives.
    std::thread::sleep(Duration::from_millis(500));
}

#[test]
fn a_parked_long_fetch_does_not_block_a_send() {
    let mut client = client_with_a_drained_session(900);
    send_long_fetch(&mut client, 902);

    let started = Instant::now();
    let sent = client.tool_call(
        903,
        "send_broadcast",
        &serde_json::json!({ "text": "hello" }),
    );
    let waited = started.elapsed();

    assert!(
        tool_error(&sent).is_none(),
        "a send next to a parked fetch is a normal send: {sent}"
    );
    assert!(
        waited < Duration::from_secs(2),
        "send_broadcast waited {waited:?} behind a parked long fetch (park cap 6 s)"
    );
}

#[test]
fn two_pings_in_flight_both_answer() {
    let mut client = client_with_a_drained_session(920);
    for id in [922, 923] {
        let ping = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": "ping", "arguments": {} }
        });
        client.send(&ping.to_string());
    }
    let (first, second) = client.recv_both_responses(922, 923);

    assert!(
        tool_error(&first).is_none(),
        "the ping that a second ping overlaps still answers: {first}"
    );
    assert!(
        tool_error(&second).is_none(),
        "the second ping answers: {second}"
    );
}

#[test]
fn a_leave_next_to_a_ping_lets_the_ping_answer() {
    let mut client = client_with_a_drained_session(930);
    let ping = serde_json::json!({
        "jsonrpc": "2.0", "id": 932, "method": "tools/call",
        "params": { "name": "ping", "arguments": {} }
    });
    client.send(&ping.to_string());
    // Give the server time to start the round before the leave arrives.
    std::thread::sleep(Duration::from_millis(500));
    let leave = serde_json::json!({
        "jsonrpc": "2.0", "id": 933, "method": "tools/call",
        "params": { "name": "leave_gossip", "arguments": {} }
    });
    client.send(&leave.to_string());
    let (pinged, left) = client.recv_both_responses(932, 933);

    assert!(
        tool_error(&pinged).is_none(),
        "a ping that a leave overlaps still answers: {pinged}"
    );
    assert_eq!(
        tool_result_json(&left).map(|json| json["ok"].clone()),
        Some(serde_json::json!(true)),
        "a leave next to a ping still closes the node: {left}"
    );
}

#[test]
fn leave_gossip_ends_a_parked_long_fetch_at_once() {
    let mut client = client_with_a_drained_session(910);
    send_long_fetch(&mut client, 912);

    let started = Instant::now();
    let leave = serde_json::json!({
        "jsonrpc": "2.0", "id": 913, "method": "tools/call",
        "params": { "name": "leave_gossip", "arguments": {} }
    });
    client.send(&leave.to_string());
    let (fetched, left) = client.recv_both_responses(912, 913);
    let waited = started.elapsed();

    assert!(
        waited < Duration::from_secs(3),
        "the leave and the parked fetch took {waited:?} to answer (park cap 6 s)"
    );
    assert_eq!(
        tool_result_json(&left).map(|json| json["ok"].clone()),
        Some(serde_json::json!(true)),
        "a leave next to a parked fetch still closes the node: {left}"
    );
    let messages = tool_result_json(&fetched).map(|json| json["messages"].clone());
    assert_eq!(
        messages,
        Some(serde_json::json!([])),
        "the loop answers a parked fetch with an empty window when it winds down: {fetched}"
    );
    let after = client.tool_call(914, "fetch_messages", &serde_json::json!({}));
    assert!(
        tool_error(&after).is_some_and(|error| error.contains("not in a gossip")),
        "a fetch after the leave has no session to read: {after}"
    );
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
    let before_seq = baseline["current_seq"].as_u64().unwrap_or(0);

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
        &serde_json::json!({ "after": before_seq }),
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
    let cursor = replay["current_seq"]
        .as_u64()
        .expect("current_seq should be set when batch non-empty");
    let all_events = replay["messages"]
        .as_array()
        .expect("the JSON field is an array in this test");
    assert_eq!(
        all_events
            .last()
            .expect("the list has an element in this test")["seq"]
            .as_u64(),
        Some(cursor),
        "current_seq must match the last event's seq in the batch"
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
                break second["current_seq"]
                    .as_u64()
                    .expect("the JSON field is a number in this test");
            }
            assert!(
                Instant::now() < deadline,
                "delta fetch never surfaced 'four'"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    assert!(
        cursor2 > cursor,
        "current_seq must advance past the old cursor"
    );

    // Fetch again with the new cursor — nothing newer, empty batch,
    // null current_seq.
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
        third["current_seq"].is_null(),
        "empty batch → null current_seq, got: {}",
        third["current_seq"]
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
        // The task that the attempt left unconfirmed must not outlive the retry. The creator may
        // not hold it, and then the cancel is refused, which is fine.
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
    // The daemon writes no entry: the joiner reports its own, as the join skill does.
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
