//! End-to-end bridge tests over the real loopback iroh path: stand up an
//! exposer + a consumer and drive HTTP through the tunnel, asserting the card
//! is rewritten, bytes round-trip, a bad token is rejected, and the 1:1
//! invariant holds.

use std::net::SocketAddr;
use std::time::Duration;

use habilis_network::iroh::endpoint::ConnectionError;
use habilis_network::iroh::{EndpointAddr, SecretKey};
use habilis_network::net::{add_peer_addr, address_book, build_peer_endpoint};
use habilis_network::protocol::{LookupOpts, Password};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::timeout;

use super::A2A_ALPN;
use super::a2a_ticket::A2aTicket;
use super::bridge::{
    Bridge, LocalSide, MAX_LOCAL_CONNECTIONS, SharedConnection, accept_loop, forward_one,
};
use super::expose_params::{bind, serve};
use super::local_gate::{LocalGate, TOKEN_HEADER};

/// A local HTTP origin that answers every connection with the same
/// `Content-Length`-framed response. Returns its `host:port`.
async fn spawn_origin(response: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("port zero asks the OS for a free port, so the bind cannot clash");
    let port = listener
        .local_addr()
        .expect("a bound listener always has a local socket address")
        .port();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let response = response.clone();
            tokio::spawn(async move {
                let mut scratch = [0u8; 2048];
                let _ = sock.read(&mut scratch).await;
                let _ = sock.write_all(&response).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("127.0.0.1:{port}")
}

/// A `Content-Length`-framed `application/json` HTTP response.
pub(super) fn json_response(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes()
}

/// A minimal Agent Card HTTP response with the given absolute `url`.
pub(super) fn card_response(url: &str) -> Vec<u8> {
    json_response(&format!(
        r#"{{"protocolVersion":"0.3.0","name":"origin","url":"{url}","skills":[]}}"#
    ))
}

/// An address on loopback whose endpoint id comes from `byte`.
pub(super) fn sample_addr(byte: u8) -> EndpointAddr {
    EndpointAddr::new(SecretKey::from_bytes(&[byte; 32]).public())
        .with_ip_addr("127.0.0.1:4242".parse().expect("the test literal parses"))
}

/// Stand up a loopback exposer forwarding to `origin`, serving with the shared
/// 1:1 slot. Returns the exposer endpoint and its ticket.
pub(super) async fn spawn_exposer(
    origin: String,
    password: Option<Password>,
) -> (habilis_network::iroh::Endpoint, A2aTicket) {
    let (endpoint, ticket, auth) = bind(LookupOpts::loopback(), password.as_ref())
        .await
        .expect("a loopback endpoint needs no network, so the bind cannot fail");
    let accept_endpoint = endpoint.clone();
    tokio::spawn(async move { serve(&accept_endpoint, &origin, &auth).await });
    (endpoint, ticket)
}

/// The bridge's own local base in these tests, and the `Host` a legitimate
/// client therefore sends.
const LOCAL_BASE: &str = "http://127.0.0.1:7777";
pub(super) const LOCAL_AUTHORITY: &str = "127.0.0.1:7777";

pub(super) fn bridge_for<'shared>(
    shared: &'shared SharedConnection,
    ticket: &A2aTicket,
    gate: LocalGate,
) -> Bridge<'shared> {
    Bridge::new(
        ticket,
        None,
        shared,
        LocalSide {
            base: LOCAL_BASE.to_owned(),
            gate,
        },
    )
}

/// Drive one HTTP request through `forward_one` (a local listener stands in for
/// the connect side's per-connection listener) and return the response.
async fn drive_gated(bridge: &Bridge<'_>, request: &[u8]) -> Vec<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let request = request.to_vec();
    let client = tokio::spawn(async move {
        let mut stream = TcpStream::connect(address).await.expect("connect local");
        stream
            .write_all(&request)
            .await
            .expect("the server side stays open until the request is fully sent");
        let mut got = read_answer(&mut stream).await;
        // A client that waits for its answer closes after it. Whatever still comes is a fault.
        let _ = stream.shutdown().await;
        let _ = stream.read_to_end(&mut got).await;
        got
    });
    let (accepted, _) = listener.accept().await.expect("accept local client");
    forward_one(bridge, accepted)
        .await
        .expect("the bridge is wired to a live origin, so one request goes through");
    client.await.expect("client task")
}

/// Drive a request carrying the gate's token, so the case under test is the
/// bridging itself rather than the gate.
async fn drive(
    shared: &SharedConnection,
    ticket: &A2aTicket,
    method_and_path: &str,
    extra: &str,
) -> Vec<u8> {
    let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let token = token.expect("a gated bridge mints a token");
    let request = format!(
        "{method_and_path} HTTP/1.1\r\nHost: {LOCAL_AUTHORITY}\r\n{TOKEN_HEADER}: {token}\r\n{extra}\r\n"
    );
    drive_gated(&bridge_for(shared, ticket, gate), request.as_bytes()).await
}

pub(super) async fn consumer(
    ticket: &A2aTicket,
) -> (habilis_network::iroh::Endpoint, SharedConnection) {
    let endpoint = build_peer_endpoint(&ticket.lookups)
        .await
        .expect("the ticket lookups are loopback, so the endpoint needs no network");
    add_peer_addr(&address_book(&endpoint), ticket.address.clone());
    let shared = SharedConnection::new(endpoint.clone(), ticket.address.clone());
    (endpoint, shared)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_rewrites_the_agent_card_url_to_the_local_base() {
    let origin = spawn_origin(card_response("http://origin.internal:9999/a2a")).await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;

    let response = drive(&shared, &ticket, "GET /.well-known/agent-card.json", "").await;

    let text = String::from_utf8_lossy(&response);
    assert!(
        text.contains(&format!(
            "{q}url{q}:{q}http://127.0.0.1:7777/a2a{q}",
            q = '"'
        )),
        "the card url must be rewritten to the local base: {text}"
    );

    consumer_endpoint.close().await;
    exposer.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bridge_forwards_a_non_card_exchange_byte_for_byte() {
    // A plain-text 200 is not a card — it must arrive unchanged.
    let response =
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\nok".to_vec();
    let origin = spawn_origin(response.clone()).await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;

    let got = drive(&shared, &ticket, "POST /message", "Content-Length: 0\r\n").await;
    assert_eq!(got, response, "non-card response forwarded verbatim");

    consumer_endpoint.close().await;
    exposer.close().await;
}

/// The local port hands out the ticket-holder's access, so it needs a gate of
/// its own.
///
/// `forward_one` presents `auth.token` itself: whoever opens the local TCP port
/// drives A2A against the remote peer with the ticket-holder's credential. That
/// is any other process on the machine, and — because a `fetch` with a
/// CORS-safelisted content type fires no preflight — any page the user visits
/// while the bridge is up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_anonymous_local_client_never_reaches_the_origin() {
    let origin = spawn_origin(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\n\r\nsecret".to_vec(),
    )
    .await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;

    let (gate, _token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let got = drive_gated(
        &bridge_for(&shared, &ticket, gate),
        b"POST /message HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Length: 0\r\n\r\n",
    )
    .await;

    let text = String::from_utf8_lossy(&got);
    assert!(
        !text.contains("secret"),
        "an untokened request reached the origin: {text}"
    );
    assert!(
        text.starts_with("HTTP/1.1 403"),
        "expected a 403 from the bridge itself, got: {text}"
    );

    consumer_endpoint.close().await;
    exposer.close().await;
}

/// The browser path, end to end: a page's `fetch` carries `Origin` and cannot
/// omit it, so it is refused before a byte crosses the tunnel — with or without
/// the token, which is what makes `--allow-anonymous` safe against a web page
/// even though it drops the token check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cross_origin_request_is_refused_even_anonymously() {
    let origin = spawn_origin(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 6\r\n\r\nsecret".to_vec(),
    )
    .await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;

    let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), true);
    assert!(token.is_none(), "--allow-anonymous mints no token");
    let request = format!(
        "POST /message HTTP/1.1\r\nHost: {LOCAL_AUTHORITY}\r\nOrigin: https://evil.example\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n\r\n"
    );
    let got = drive_gated(&bridge_for(&shared, &ticket, gate), request.as_bytes()).await;

    let text = String::from_utf8_lossy(&got);
    assert!(
        !text.contains("secret"),
        "a cross-origin request reached the origin: {text}"
    );
    assert!(
        text.starts_with("HTTP/1.1 403"),
        "expected a 403 from the bridge itself, got: {text}"
    );

    consumer_endpoint.close().await;
    exposer.close().await;
}

/// Whether a new connection to `address` gets any answer.
pub(super) async fn gets_an_answer(address: SocketAddr) -> bool {
    let mut client = TcpStream::connect(address).await.expect("connect local");
    let _ = client.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let answer = timeout(STUCK_AFTER, read_to(&mut client, "\r\n\r\n")).await;
    answer.is_ok_and(|head| head.is_some())
}

/// A bridge runs for months, and any local process can open connections to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_bridge_closes_a_new_connection() {
    let origin = spawn_origin(Vec::new()).await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;
    let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let token = token.expect("a gated bridge mints a token");
    // The bridge answers `CONNECT` itself, and a client that was heard has no time limit.
    let heard = request_with(&token, "CONNECT other.example:443");
    let bridge = bridge_for(&shared, &ticket, gate);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let fill = async {
        let mut held = Vec::new();
        for _ in 0..MAX_LOCAL_CONNECTIONS {
            let mut client = TcpStream::connect(address).await.expect("connect local");
            client
                .write_all(heard.as_bytes())
                .await
                .expect("a place is free");
            held.push(client);
        }
        for turn in MAX_LOCAL_CONNECTIONS..10 * MAX_LOCAL_CONNECTIONS {
            let mut late = TcpStream::connect(address).await.expect("connect local");
            let end = timeout(STUCK_AFTER, late.read_u8()).await;
            assert!(
                end.is_ok_and(|byte| byte.is_err()),
                "the bridge holds {turn} connections and takes 1 more"
            );
        }
        // One client leaves, and its place is free again.
        drop(held.pop());
        let mut refused = 0;
        while !gets_an_answer(address).await {
            refused += 1;
            assert!(
                refused < 50,
                "a place is free, and the bridge still refuses"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        () = fill => {}
        ended = accept_loop(&bridge, &listener) => panic!("the bridge ended: {ended:?}"),
    }
    consumer_endpoint.close().await;
    exposer.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_secret_is_rejected_on_a_passworded_bridge() {
    let origin = spawn_origin(card_response("http://origin:9999/a2a")).await;
    let password = Password::new("hunter2".to_owned());
    let (exposer, ticket) = spawn_exposer(origin, Some(password)).await;
    assert!(ticket.password, "the ticket must carry the password flag");
    let (consumer_endpoint, _shared) = consumer(&ticket).await;

    // Impostor: present the raw ticket secret (what a directory ad leaks)
    // instead of the password-stretched token.
    let connection = consumer_endpoint
        .connect(ticket.address.clone(), A2A_ALPN)
        .await
        .expect("dial");
    let (mut send, mut recv) = connection.open_bi().await.expect("open stream");
    send.write_all(ticket.secret.as_bytes())
        .await
        .expect("write token");
    let _ = recv.read_to_end(64).await;
    let closed = connection.close_reason();
    assert!(
        matches!(
            closed,
            Some(ConnectionError::ApplicationClosed(ref frame)) if u64::from(frame.error_code) == 3
        ),
        "raw secret must be closed with the wrong-password code, got {closed:?}"
    );

    consumer_endpoint.close().await;
    exposer.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_consumer_is_refused_while_the_bridge_is_paired() {
    let origin = spawn_origin(card_response("http://origin:9999/a2a")).await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;

    // Consumer A drives a request — that guarantees the exposer accepted and
    // claimed the 1:1 slot. Keeping A's endpoint + connection alive holds it.
    let (endpoint_a, shared_a) = consumer(&ticket).await;
    let _ = drive(&shared_a, &ticket, "GET /", "").await;
    let conn_a = shared_a.get().await.expect("A's connection stays live");
    assert!(conn_a.close_reason().is_none(), "A holds the pairing");

    // Consumer B: a second connection must be closed with BRIDGE_BUSY (4).
    let (endpoint_b, _shared_b) = consumer(&ticket).await;
    let conn_b = endpoint_b
        .connect(ticket.address.clone(), A2A_ALPN)
        .await
        .expect("B dial");
    let closed = conn_b.closed().await;
    assert!(
        matches!(
            closed,
            ConnectionError::ApplicationClosed(ref frame) if u64::from(frame.error_code) == 4
        ),
        "a second consumer must be refused with the bridge-busy code, got {closed:?}"
    );

    endpoint_a.close().await;
    endpoint_b.close().await;
    exposer.close().await;
}

/// Close `socket`. With no time to linger, the close is a reset.
pub(super) fn close(socket: TcpStream, breaks: bool) {
    if breaks {
        socket.set_zero_linger().expect("the socket is open");
    }
    drop(socket);
}

/// How long an answer that was already sent can take on loopback before the bridge counts as stuck.
pub(super) const STUCK_AFTER: Duration = Duration::from_secs(5);

/// An origin that keeps its connection open: it answers request number N with answer number N. Each
/// request head goes to the returned receiver as it came.
async fn spawn_keep_alive_origin(answers: Vec<Vec<u8>>) -> (String, UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("port zero asks the OS for a free port, so the bind cannot clash");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let (seen, requests) = unbounded_channel();
    tokio::spawn(async move {
        let mut answers = answers.into_iter();
        while let Ok((mut sock, _)) = listener.accept().await {
            while let Some(head) = read_to(&mut sock, "\r\n\r\n").await {
                let _ = seen.send(head);
                let answer = answers.next().unwrap_or_default();
                let _ = sock.write_all(&answer).await;
            }
        }
    });
    (address.to_string(), requests)
}

/// 1 answer to a `GET`, as its own head frames it. An answer that breaks off gives what came.
async fn read_answer(stream: &mut TcpStream) -> Vec<u8> {
    let mut got = Vec::new();
    while !got.ends_with(b"\r\n\r\n") {
        let Ok(byte) = stream.read_u8().await else {
            return got;
        };
        got.push(byte);
    }
    let head = String::from_utf8_lossy(&got).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "));
    let length: Option<usize> =
        length.map(|length| length.parse().expect("the origin of a test sends a number"));
    let end = length.map(|length| got.len() + length);
    let chunked = head.contains("transfer-encoding: chunked");
    let bodiless = head.starts_with("http/1.1 204");
    let complete = |read: &[u8]| match end {
        Some(end) => read.len() == end,
        None => bodiless || (chunked && read.ends_with(b"0\r\n\r\n")),
    };
    while !complete(&got) {
        let Ok(byte) = stream.read_u8().await else {
            break;
        };
        got.push(byte);
    }
    got
}

/// Send 1 request after the other on 1 local connection of a bridge at `base`. The origin answers
/// request number N with response number N and closes, `piece` bytes at a time.
pub(super) async fn through_the_bridge(base: &str, responses: &[&[u8]], piece: usize) -> Vec<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let answers: Vec<Vec<u8>> = responses.iter().map(|response| response.to_vec()).collect();
    let count = answers.len();
    tokio::spawn(async move {
        for answer in answers {
            let (mut sock, _) = listener.accept().await.expect("accept the exposer");
            let _ = sock.set_nodelay(true);
            let _head = read_to(&mut sock, "\r\n\r\n").await;
            for part in answer.chunks(piece) {
                let _ = sock.write_all(part).await;
                tokio::task::yield_now().await;
            }
            let _ = sock.shutdown().await;
        }
    });
    let (exposer, ticket) = spawn_exposer(address.to_string(), None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;
    let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let token = token.expect("a gated bridge mints a token");
    let base = base.to_owned();
    let bridge = Bridge::new(&ticket, None, &shared, LocalSide { base, gate });

    let local = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("port zero is always free");
    let at = local
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let mut client = TcpStream::connect(at).await.expect("connect local");
    let (accepted, _) = local.accept().await.expect("accept local client");
    let ask = async move {
        let mut got = Vec::new();
        for _ in 0..count {
            let _ = client
                .write_all(request_with(&token, "GET /.well-known/agent-card.json").as_bytes())
                .await;
            got.extend(read_answer(&mut client).await);
        }
        got
    };
    // The end of the bridge is no matter here: it reports an origin that broke off as an error.
    let (got, _ended) = tokio::join!(ask, forward_one(&bridge, accepted));
    consumer_endpoint.close().await;
    exposer.close().await;
    got
}

/// Everything up to the first `end`, or `None` when the stream closes before it.
pub(super) async fn read_to(stream: &mut TcpStream, end: &str) -> Option<String> {
    let mut got = Vec::new();
    while !got.ends_with(end.as_bytes()) {
        got.push(stream.read_u8().await.ok()?);
    }
    Some(String::from_utf8_lossy(&got).into_owned())
}

/// Send each request on 1 local connection that stays open, and read its answer up to the text beside
/// it. An answer is `None` when it is not there after [`STUCK_AFTER`].
async fn ask_on_one_connection(
    bridge: &Bridge<'_>,
    requests: &[(String, &str)],
) -> Vec<Option<String>> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let mut client = TcpStream::connect(address).await.expect("connect local");
    let (accepted, _) = listener.accept().await.expect("accept local client");
    let ask = async {
        let mut answers = Vec::new();
        for (request, end) in requests {
            client
                .write_all(request.as_bytes())
                .await
                .expect("the bridge holds the connection open between 2 requests");
            let answer = timeout(STUCK_AFTER, read_to(&mut client, end)).await;
            answers.push(answer.ok().flatten());
        }
        answers
    };
    tokio::select! {
        answers = ask => answers,
        ended = forward_one(bridge, accepted) => panic!("the bridge left an open client: {ended:?}"),
    }
}

fn request_with(token: &str, line: &str) -> String {
    format!("{line} HTTP/1.1\r\nHost: {LOCAL_AUTHORITY}\r\n{TOKEN_HEADER}: {token}\r\n\r\n")
}

/// HTTP lets an answer name the length of a body that it does not carry. The client waits for the head
/// only, so the bridge must not wait for more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_with_no_body_arrives_on_an_open_connection() {
    let mut stuck = Vec::new();
    for (method, status) in [
        ("GET", "204 No Content"),
        ("HEAD", "200 OK"),
        ("HEAD", "404 Not Found"),
        ("GET", "304 Not Modified"),
    ] {
        let length = if status.starts_with("204") {
            ""
        } else {
            "Content-Length: 40\r\n"
        };
        let answer = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{length}\r\n");
        let (origin, _requests) = spawn_keep_alive_origin(vec![answer.into_bytes()]).await;
        let (exposer, ticket) = spawn_exposer(origin, None).await;
        let (consumer_endpoint, shared) = consumer(&ticket).await;
        let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
        let token = token.expect("a gated bridge mints a token");

        let request = (request_with(&token, &format!("{method} /")), "\r\n\r\n");
        let answers = ask_on_one_connection(&bridge_for(&shared, &ticket, gate), &[request]).await;
        match &answers[0] {
            Some(head) => assert!(
                head.starts_with(&format!("HTTP/1.1 {status}")),
                "the client got another answer than the one of the origin: {head}"
            ),
            None => stuck.push(format!("{method} {status}")),
        }

        consumer_endpoint.close().await;
        exposer.close().await;
    }
    assert!(
        stuck.is_empty(),
        "the origin answered, and the client still waits: {stuck:?}"
    );
}

/// The bridge must know where an answer with no body ends, or it takes the next one for its body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_after_an_answer_with_no_body_is_rewritten() {
    let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 40\r\n\r\n";
    let card = card_response("http://origin.internal:9999/a2a");
    let (origin, _requests) = spawn_keep_alive_origin(vec![head.to_vec(), card]).await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;
    let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let token = token.expect("a gated bridge mints a token");

    let requests = [
        (request_with(&token, "HEAD /"), "\r\n\r\n"),
        (request_with(&token, "GET /"), "}"),
    ];
    let answers = ask_on_one_connection(&bridge_for(&shared, &ticket, gate), &requests).await;
    let first = answers[0].as_deref().unwrap_or_default();
    assert!(
        first.starts_with("HTTP/1.1 200"),
        "the first answer is not the one of the origin: {first}"
    );
    let second = answers[1].as_deref().unwrap_or_default();
    assert!(
        second.contains("http://127.0.0.1:7777/a2a"),
        "the client got an address that it cannot reach: {second}"
    );

    consumer_endpoint.close().await;
    exposer.close().await;
}

/// The token is a secret between the local client and the bridge. The origin has no use for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_request_of_a_connection_carries_the_token_to_the_origin() {
    let answer = json_response("{}");
    let (origin, mut requests) = spawn_keep_alive_origin(vec![answer.clone(), answer]).await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;
    let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let token = token.expect("a gated bridge mints a token");

    let request = (request_with(&token, "GET /"), "{}");
    let answers = ask_on_one_connection(
        &bridge_for(&shared, &ticket, gate),
        &[request.clone(), request],
    )
    .await;
    assert!(
        answers.iter().all(Option::is_some),
        "both requests must reach the origin, or this test shows nothing: {answers:?}"
    );
    for number in 1..=2 {
        let head = requests
            .recv()
            .await
            .expect("the origin answered, so it saw a request");
        assert!(
            !head.contains(&token),
            "request {number} gave the secret of the bridge to the origin"
        );
    }

    consumer_endpoint.close().await;
    exposer.close().await;
}
