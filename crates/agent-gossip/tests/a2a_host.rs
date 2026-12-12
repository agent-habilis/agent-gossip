#![expect(
    missing_docs,
    reason = "an integration test crate has no public docs; the module path names it"
)]

use std::io::{Read, Write};
use std::net::TcpStream;

use agent_gossip_test_fixtures as common;
use common::{Node, wait_a2a};
use serde_json::Value;

/// Send `request` verbatim to 127.0.0.1:`port`; return the status code and the body of the answer.
fn raw_answer(port: u16, request: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to the a2a port");
    stream
        .write_all(request.as_bytes())
        .expect("the server stays up until the client has sent its request");
    let mut raw = String::new();
    stream
        .read_to_string(&mut raw)
        .expect("the server closes the connection after the answer (Connection: close)");
    let status_code = raw.split_whitespace().nth(1);
    let status = status_code
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no numeric status code in the answer: {raw:?}"));
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    (status, body)
}

/// The header lines, each closed by CRLF.
fn header_block(header_lines: &[String]) -> String {
    header_lines.iter().fold(String::new(), |mut block, line| {
        block.push_str(line);
        block.push_str("\r\n");
        block
    })
}

/// A GET with the given header lines (each without its line end), then `Connection: close`.
fn get_with(path: &str, header_lines: &[String]) -> String {
    let headers = header_block(header_lines);
    format!("GET {path} HTTP/1.1\r\n{headers}Connection: close\r\n\r\n")
}

/// A JSON-RPC POST (`ListTasks`) with the given header lines and token.
fn post_with(path: &str, token: &str, header_lines: &[String]) -> String {
    let payload = r#"{"jsonrpc":"2.0","id":1,"method":"ListTasks","params":{}}"#;
    let headers = header_block(header_lines);
    format!(
        "POST {path} HTTP/1.1\r\n{headers}Authorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
}

/// The body every refused Host gets: fixed, and without the Host that was sent.
const FORBIDDEN_BODY: &str = r#"{"error":"forbidden host"}"#;

/// What the body of an answer must be, besides its status; `None` when it is as wanted.
type BodyCheck = fn(&str) -> Option<String>;

fn any_body(_body: &str) -> Option<String> {
    None
}

fn forbidden_body(body: &str) -> Option<String> {
    (body != FORBIDDEN_BODY).then(|| format!("body is {body:?}, not {FORBIDDEN_BODY}"))
}

fn rpc_success_body(body: &str) -> Option<String> {
    let Ok(answer) = serde_json::from_str::<Value>(body) else {
        return Some(format!("body is not JSON: {body:?}"));
    };
    (!answer["error"].is_null() || answer["result"].is_null())
        .then(|| format!("not a JSON-RPC success: {body}"))
}

fn host(value: &str) -> Vec<String> {
    vec![format!("Host: {value}")]
}

/// The daemon does not serve a peer card for itself, so the peer-card route is probed with the
/// key of the joined member `a2a-peer`, read from that member's card once the roster has it.
fn joined_member_key(port: u16) -> String {
    let member_path = "/peers/a2a-peer/.well-known/agent-card.json";
    let served = common::wait_until(
        || usize::from(common::http_get(port, member_path).0 == 200),
        1,
        common::CONNECT_TIMEOUT,
    );
    assert_eq!(served, 1, "the joined member's card is never served");
    let (_, member_card) = common::http_get(port, member_path);
    let member_card: Value = serde_json::from_str(&member_card)
        .expect("the daemon builds the peer card from its roster as JSON");
    member_card["supportedInterfaces"][0]["url"]
        .as_str()
        .expect("the first interface of a peer card is the gossip interface, whose url is the key")
        .to_owned()
}

#[test]
fn the_a2a_endpoint_serves_only_a_loopback_host() {
    let state_file = std::env::temp_dir().join(format!(
        "agent-gossip-a2a-host-{}.state.json",
        std::process::id()
    ));
    let state_str = state_file.to_string_lossy().to_string();
    let (node, mesh) =
        Node::create_args("a2ahost", &["--a2a-serve", "--state-file", &state_str], &[]);
    let joiner = Node::join(&mesh, "a2a-peer");
    assert!(node.wait_ready(&mesh), "the daemon socket never appeared");
    assert!(joiner.wait_ready(&mesh), "the joiner socket never appeared");
    let (port, token) = wait_a2a(&state_file);

    let member_key = joined_member_key(port);
    let own_card_path = "/.well-known/agent-card.json".to_owned();
    let peer_card_path = format!("/peers/{member_key}/.well-known/agent-card.json");
    let rpc_path = "/".to_owned();

    let mut wrong: Vec<String> = Vec::new();
    let mut expect = |label: &str, request: String, want: u16, body_check: BodyCheck| {
        let (got, body) = raw_answer(port, &request);
        if got != want {
            wrong.push(format!("{label}: want {want}, got {got}"));
        } else if let Some(problem) = body_check(&body) {
            wrong.push(format!("{label}: {problem}"));
        }
    };

    // Refused: not a loopback Host, no Host, or more than one Host. A DNS-rebinding name that
    // resolves to 127.0.0.1 arrives with its own foreign Host and gets 403 before routing. A plain
    // cross-origin fetch to 127.0.0.1:<port> sends a loopback Host and passes this check. For a
    // card GET that needs no token, but the answer carries no CORS permission, so the page's
    // JavaScript cannot read it; for JSON-RPC the bearer token is what stops it.
    let foreign_hosts = [
        (
            "Host: 127.0.0.1.evil.example",
            host("127.0.0.1.evil.example"),
        ),
        (
            "Host: localhost.evil.example",
            host("localhost.evil.example"),
        ),
        ("Host: localhost:abc", host("localhost:abc")),
        ("Host: evil.example", host("evil.example")),
        (
            "Host: evil.example:<port>",
            host(&format!("evil.example:{port}")),
        ),
        ("no Host", Vec::new()),
        (
            "two Host headers",
            vec!["Host: 127.0.0.1".to_owned(), "Host: 127.0.0.1".to_owned()],
        ),
    ];
    for (label, headers) in &foreign_hosts {
        expect(
            &format!("own card, {label}"),
            get_with(&own_card_path, headers),
            403,
            forbidden_body,
        );
        expect(
            &format!("peer card, {label}"),
            get_with(&peer_card_path, headers),
            403,
            forbidden_body,
        );
        expect(
            &format!("POST with a valid token, {label}"),
            post_with(&rpc_path, &token, headers),
            403,
            forbidden_body,
        );
    }

    // Accepted: both loopback names, with or without a port, in any letter case.
    let loopback_hosts = [
        "127.0.0.1".to_owned(),
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("LOCALHOST:{port}"),
    ];
    for name in &loopback_hosts {
        expect(
            &format!("own card, Host: {name}"),
            get_with(&own_card_path, &host(name)),
            200,
            any_body,
        );
        expect(
            &format!("peer card, Host: {name}"),
            get_with(&peer_card_path, &host(name)),
            200,
            any_body,
        );
        expect(
            &format!("POST with a valid token, Host: {name}"),
            post_with(&rpc_path, &token, &host(name)),
            200,
            rpc_success_body,
        );
    }
    // A token that is well formed but wrong, or the right digits in the wrong case, is refused.
    let first_digit = if token.starts_with('0') { "1" } else { "0" };
    let one_digit_off = format!("{first_digit}{}", &token[1..]);
    for (label, bad_token) in [
        ("a wrong token", "not-the-token".to_owned()),
        ("a well-formed wrong token", one_digit_off),
        ("the token in uppercase", token.to_uppercase()),
    ] {
        expect(
            &format!("POST with {label}, Host: 127.0.0.1"),
            post_with(&rpc_path, &bad_token, &host("127.0.0.1")),
            401,
            any_body,
        );
    }

    let _ = std::fs::remove_file(&state_file);
    assert!(
        wrong.is_empty(),
        "{} case(s) answered unexpectedly:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
