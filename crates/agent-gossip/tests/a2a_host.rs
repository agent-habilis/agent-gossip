//! The `--a2a-serve` localhost endpoint must serve only requests that name a loopback `Host`.
//! A browser page on another origin, or a DNS-rebinding name that resolves to 127.0.0.1, sends
//! its own `Host`; the endpoint refuses it with 403 before routing, for cards and JSON-RPC alike.
//! Raw HTTP/1.1 over `std::net::TcpStream`: the bytes are the contract.

use std::io::{Read, Write};
use std::net::TcpStream;

use agent_gossip_test_fixtures as common;
use common::{Node, wait_a2a};
use serde_json::Value;

/// Send `request` verbatim to 127.0.0.1:`port`; return the status code of the answer.
fn raw_status(port: u16, request: &str) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to the a2a port");
    stream
        .write_all(request.as_bytes())
        .expect("the server stays up until the client has sent its request");
    let mut raw = String::new();
    stream
        .read_to_string(&mut raw)
        .expect("the server closes the connection after the answer (Connection: close)");
    let status_code = raw.split_whitespace().nth(1);
    status_code
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no numeric status code in the answer: {raw:?}"))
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

/// A JSON-RPC POST (`tasks/list`) with the given header lines and token.
fn post_with(path: &str, token: &str, header_lines: &[String]) -> String {
    let payload = r#"{"jsonrpc":"2.0","id":1,"method":"tasks/list","params":{}}"#;
    let headers = header_block(header_lines);
    format!(
        "POST {path} HTTP/1.1\r\n{headers}Authorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    )
}

fn host(value: &str) -> Vec<String> {
    vec![format!("Host: {value}")]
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

    // The daemon does not serve a peer card for itself, so the peer-card route is probed with the
    // key of the joined member, read from that member's card.
    let member_path = "/peers/a2a-peer/.well-known/agent-card.json";
    let served = common::wait_until(
        || usize::from(common::http_get(port, member_path).0 == 200),
        1,
        common::CONNECT_TIMEOUT,
    );
    assert_eq!(served, 1, "the joined member's card is never served");
    let (_, member_card) = common::http_get(port, member_path);
    let member_card: Value = serde_json::from_str(&member_card)
        .expect("a relayed peer card keeps the JSON form it was published in");
    let member_key = member_card["supportedInterfaces"][0]["url"]
        .as_str()
        .expect("the first interface of a peer card is the gossip interface, whose url is the key")
        .to_owned();
    let own_card_path = "/.well-known/agent-card.json".to_owned();
    let peer_card_path = format!("/peers/{member_key}/.well-known/agent-card.json");
    let rpc_path = "/".to_owned();

    let mut wrong: Vec<String> = Vec::new();
    let mut expect = |label: &str, request: String, want: u16| {
        let got = raw_status(port, &request);
        if got != want {
            wrong.push(format!("{label}: want {want}, got {got}"));
        }
    };

    // Refused: not a loopback Host, no Host, or more than one Host.
    let foreign_hosts = [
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
        );
        expect(
            &format!("peer card, {label}"),
            get_with(&peer_card_path, headers),
            403,
        );
    }
    expect(
        "POST with a valid token, Host: evil.example",
        post_with(&rpc_path, &token, &host("evil.example")),
        403,
    );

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
        );
        expect(
            &format!("peer card, Host: {name}"),
            get_with(&peer_card_path, &host(name)),
            200,
        );
        expect(
            &format!("POST with a valid token, Host: {name}"),
            post_with(&rpc_path, &token, &host(name)),
            200,
        );
    }
    expect(
        "POST with a wrong token, Host: 127.0.0.1",
        post_with(&rpc_path, "not-the-token", &host("127.0.0.1")),
        401,
    );

    let _ = std::fs::remove_file(&state_file);
    assert!(
        wrong.is_empty(),
        "{} case(s) answered unexpectedly:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
