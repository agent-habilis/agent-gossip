use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};
use tokio::time::timeout;

use super::bridge::{self, FIRST_HEAD_WITHIN, MAX_LOCAL_CONNECTIONS};
use super::local_gate::{LocalGate, TOKEN_HEADER};
use super::tests::{
    LOCAL_AUTHORITY, STUCK_AFTER, bridge_for, close, consumer, gets_an_answer, read_to,
    spawn_exposer,
};

const ASK_FOR_A_WEBSOCKET: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\n";
const HEAD_END: &str = "\r\n\r\n";
const SWITCHED: &[u8] = b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: aBc=\r\n\r\n";

/// An origin that reads each request head, reports it, and then does `act`.
async fn acting_origin<Act, Done>(act: Act) -> (String, UnboundedReceiver<String>)
where
    Act: Fn(TcpStream) -> Done + Send + 'static,
    Done: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("port zero is always free");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let (seen, requests) = unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            if let Some(head) = read_to(&mut sock, HEAD_END).await {
                let _ = seen.send(head);
                tokio::spawn(act(sock));
            }
        }
    });
    (address.to_string(), requests)
}

/// An origin that sends `answer` and closes.
async fn saying(answer: impl Into<Vec<u8>>) -> (String, UnboundedReceiver<String>) {
    let answer: Vec<u8> = answer.into();
    acting_origin(move |mut sock| {
        let answer = answer.clone();
        async move {
            let _ = sock.write_all(&answer).await;
        }
    })
    .await
}

/// Give a client of a bridge to `origin` to `act`. The bridge must end when the client is gone.
async fn with_client(origin: String, act: impl AsyncFnOnce(TcpStream, &str)) {
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;
    let (gate, token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let token = token.expect("a gated bridge mints a token");
    let bridge = bridge_for(&shared, &ticket, gate);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let client = TcpStream::connect(address).await.expect("connect local");
    let (accepted, _) = listener.accept().await.expect("accept local client");
    // The time starts when the client is gone, because `act` can move the clock.
    let (gone, client_gone) = oneshot::channel();
    let acts = async {
        act(client, &token).await;
        let _ = gone.send(());
    };
    let overdue = async {
        let _ = client_gone.await;
        tokio::time::sleep(STUCK_AFTER).await;
    };
    tokio::select! {
        _ = async { tokio::join!(acts, bridge::forward_one(&bridge, accepted)) } => {}
        () = overdue => panic!("the client is gone, and the bridge still serves it"),
    }
    consumer_endpoint.close().await;
    exposer.close().await;
}

/// A request with the token and the header lines `extra`.
fn request(token: &str, line: &str, extra: &str) -> String {
    format!("{line} HTTP/1.1\r\nHost: {LOCAL_AUTHORITY}\r\n{TOKEN_HEADER}: {token}\r\n{extra}\r\n")
}

async fn ask(client: &mut TcpStream, request: &str) -> String {
    client
        .write_all(request.as_bytes())
        .await
        .expect("the bridge reads the request");
    next_head(client).await
}

async fn next_head(client: &mut TcpStream) -> String {
    timeout(STUCK_AFTER, read_to(client, HEAD_END))
        .await
        .expect("the answer is on its way")
        .expect("the bridge answers before it closes")
}

async fn read_exactly(stream: &mut TcpStream, count: usize) -> Vec<u8> {
    let mut got = vec![0; count];
    timeout(STUCK_AFTER, stream.read_exact(&mut got))
        .await
        .expect("the bytes are on their way")
        .expect("the bridge holds the connection open");
    got
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_websocket_changes_the_protocol() {
    for (offer, passes) in [
        ("websocket", true),
        ("WebSocket", true),
        ("h2c, websocket", true),
        ("h2c", false),
        ("TLS/1.0", false),
        ("foo", false),
    ] {
        offer_to_change(offer, passes).await;
    }
}

/// Ask for the protocols of `offer`. The origin agrees if `passes`, and the client then gets raw bytes.
async fn offer_to_change(offer: &str, passes: bool) {
    let (origin, mut requests) = acting_origin(move |mut sock| async move {
        if !passes {
            let _ = sock.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await;
            return;
        }
        // The first raw bytes come together with the 101.
        let _ = sock.write_all(&[SWITCHED, b"hello"].concat()).await;
        let mut echo = [0; 4];
        let _ = sock.read_exact(&mut echo).await;
        let _ = sock.write_all(&echo).await;
    })
    .await;
    with_client(origin, async |mut client, token| {
        let extra = format!(
            "Connection: Upgrade, X-Name, HTTP2-Settings\r\nUpgrade: {offer}\r\nX-Name: 1\r\nHTTP2-Settings: AA\r\nSec-WebSocket-Key: kEy=\r\n"
        );
        let answer = ask(&mut client, &request(token, "GET /", &extra)).await;
        assert_eq!(answer.contains(" 101 "), passes, "{offer}: {answer}");
        if passes {
            assert!(
                answer.contains("Sec-WebSocket-Accept: aBc="),
                "a client checks this value: {answer}"
            );
            assert_eq!(
                read_exactly(&mut client, 5).await,
                b"hello",
                "the origin speaks first"
            );
            client.write_all(b"ping").await.expect("the raw bytes go up");
            assert_eq!(
                read_exactly(&mut client, 4).await,
                b"ping",
                "the origin sends each byte back"
            );
        }
        let seen = requests.recv().await.expect("the origin got the request");
        assert!(seen.contains("Sec-WebSocket-Key: kEy="), "{seen}");
        let seen = seen.to_ascii_lowercase();
        assert_eq!(seen.contains("upgrade: websocket"), passes, "{seen}");
        for name in [TOKEN_HEADER, "x-name", "http2-settings", "h2c", "tls/1.0"] {
            assert!(!seen.contains(name), "{offer} takes {name} along: {seen}");
        }
    })
    .await;
}

/// hyper can read the first frame together with the request. It must reach the origin once, and before
/// what comes later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frame_that_comes_with_the_upgrade_is_not_lost() {
    let (got, mut frames) = unbounded_channel();
    let (origin, _requests) = acting_origin(move |mut sock| {
        let got = got.clone();
        async move {
            let _ = sock.write_all(SWITCHED).await;
            let mut bytes = Vec::new();
            let _ = sock.read_to_end(&mut bytes).await;
            let _ = got.send(bytes);
        }
    })
    .await;
    with_client(origin, async |mut client, token| {
        let extra = "Connection: Upgrade\r\nUpgrade: websocket\r\n";
        let head = request(token, "GET /", extra);
        ask(&mut client, &format!("{head}first")).await;
        client
            .write_all(b"later")
            .await
            .expect("the raw bytes go up");
        drop(client);
        // The bridge of a user outlives its clients, so the QUIC connection is open here too.
        let read = timeout(STUCK_AFTER, frames.recv()).await;
        let read = read.expect("the client is gone, and the origin still waits");
        assert_eq!(
            read.as_deref(),
            Some(b"firstlater".as_slice()),
            "each frame 1 time, in order"
        );
    })
    .await;
}

/// Send `first`, and no more until the bridge leaves.
async fn say_and_stay_open(mut sock: TcpStream, first: String) {
    let _ = sock.write_all(first.as_bytes()).await;
    let _ = sock.read_u8().await;
}

/// An answer can stay open for hours, and what it says must not wait for its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_part_of_an_open_json_answer_arrives_at_once() {
    for (kind, framing, part) in [
        ("json", "Transfer-Encoding: chunked", "7\r\n{\"n\":1}\r\n"),
        (
            "jsonl",
            "Transfer-Encoding: chunked",
            "8\r\n{\"n\":1}\n\r\n",
        ),
        ("jsonl", "Content-Length: 1000", "{\"n\":1}\n"),
    ] {
        let head =
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/{kind}\r\n{framing}\r\n\r\n");
        let first = format!("{head}{part}");
        let (origin, _requests) =
            acting_origin(move |sock| say_and_stay_open(sock, first.clone())).await;
        with_client(origin, async |mut client, token| {
            let answer = ask(&mut client, &request(token, "GET /", "")).await;
            assert!(answer.starts_with("HTTP/1.1 200"), "{kind}: {answer}");
            let got = read_exactly(&mut client, part.len()).await;
            assert_eq!(got, part.as_bytes(), "{kind}, {framing}");
        })
        .await;
    }
}

/// What 1 request holds between a fast origin and a client that reads nothing. The parts are the QUIC
/// receive window of the engine (16 MiB), the buffers of hyper (4 times 0.4 MB), and the sockets of
/// the system.
const HELD_FOR_A_SLOW_CLIENT: usize = 24 << 20;

/// Send far more than the bridge can hold, and report each part that is out.
async fn send_and_count(mut sock: TcpStream, sent: UnboundedSender<usize>) {
    let length = 10 * HELD_FOR_A_SLOW_CLIENT;
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
    let _ = sock.write_all(head.as_bytes()).await;
    let part = vec![7; 64 << 10];
    let mut left = length / part.len();
    while left > 0 && sock.write_all(&part).await.is_ok() {
        left -= 1;
        let _ = sent.send(part.len());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_client_holds_the_origin_back() {
    let (sent, mut parts) = unbounded_channel();
    let (origin, _requests) = acting_origin(move |sock| send_and_count(sock, sent.clone())).await;
    with_client(origin, async |mut client, token| {
        ask(&mut client, &request(token, "GET /", "")).await;
        let mut held = 0;
        // The origin is held back when it writes nothing for a while.
        while let Ok(Some(part)) = timeout(STUCK_AFTER / 5, parts.recv()).await {
            held += part;
            assert!(held < HELD_FOR_A_SLOW_CLIENT, "nobody reads: {held} bytes");
        }
        println!("held for a slow client: {held} bytes");
    })
    .await;
}

/// A page can open a WebSocket to a local port, and the browser asks nobody before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gate_judges_a_websocket_too() {
    let upgrade = "Connection: Upgrade\r\nUpgrade: websocket\r\n";
    let token = |token: &str| format!("{TOKEN_HEADER}: {token}\r\n");
    for (name, host, token_lines, origin_header) in [
        (
            "an origin",
            LOCAL_AUTHORITY,
            1,
            "Origin: https://evil.example\r\n",
        ),
        ("no token", LOCAL_AUTHORITY, 0, ""),
        ("a wrong host", "evil.example:7777", 1, ""),
    ] {
        let (origin, mut requests) = saying(SWITCHED).await;
        with_client(origin, async |mut client, secret| {
            let secret = token(secret).repeat(token_lines);
            let head =
                format!("GET / HTTP/1.1\r\nHost: {host}\r\n{secret}{origin_header}{upgrade}\r\n");
            let answer = ask(&mut client, &head).await;
            assert!(answer.starts_with("HTTP/1.1 403"), "{name}: {answer}");
        })
        .await;
        assert!(requests.try_recv().is_err(), "{name} reached the origin");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_websocket_ends_after_the_last_bytes_of_the_origin() {
    let (origin, _requests) = saying([SWITCHED, b"last"].concat()).await;
    with_client(origin, async |mut client, token| {
        ask(&mut client, &request(token, "GET /", ASK_FOR_A_WEBSOCKET)).await;
        let mut rest = Vec::new();
        timeout(STUCK_AFTER, client.read_to_end(&mut rest))
            .await
            .expect("the origin is gone, and the client still waits")
            .expect("the end is clean");
        assert_eq!(rest, b"last", "a message sent before the close is lost");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_hears_that_the_client_of_a_websocket_left() {
    let (left, mut client_left) = unbounded_channel();
    let (origin, _requests) = acting_origin(move |mut sock| {
        let left = left.clone();
        async move {
            let _ = sock.write_all(SWITCHED).await;
            let _ = left.send(sock.read(&mut [0; 1]).await.unwrap_or(0));
        }
    })
    .await;
    with_client(origin, async |mut client, token| {
        ask(&mut client, &request(token, "GET /", ASK_FOR_A_WEBSOCKET)).await;
    })
    .await;
    let read = timeout(STUCK_AFTER, client_left.recv()).await;
    assert_eq!(
        read.expect("the client is gone, and the origin still waits"),
        Some(0),
        "the origin reads the end"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_101_that_nobody_asked_for_is_an_error() {
    let (origin, _requests) = saying(SWITCHED).await;
    with_client(origin, async |mut client, token| {
        let answer = ask(&mut client, &request(token, "GET /", "")).await;
        assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    })
    .await;
}

/// The head is with the client already, so only the end of the connection can tell of the break.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streamed_answer_that_breaks_off_has_no_clean_end() {
    for (framing, body) in [
        ("content-length: 40\r\n", "half"),
        ("transfer-encoding: chunked\r\n", "4\r\nhalf\r\n"),
    ] {
        let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n{framing}\r\n{body}");
        let (origin, _requests) = saying(answer).await;
        with_client(origin, async |mut client, token| {
            let head = ask(&mut client, &request(token, "GET /", "")).await;
            assert!(
                head.to_ascii_lowercase().contains(framing),
                "the client cannot tell that the answer is cut: {head}"
            );
            let mut rest = Vec::new();
            let end = timeout(STUCK_AFTER, client.read_to_end(&mut rest)).await;
            let _ = end.expect("the origin is gone, and the client still waits");
            let rest = String::from_utf8_lossy(&rest);
            assert!(rest.contains("half"), "{rest}");
            assert!(
                !rest.ends_with("0\r\n\r\n"),
                "the client takes a half answer for a whole one: {rest}"
            );
        })
        .await;
    }
}

/// With no length and no chunks, the origin has only its connection to tell of a break. The bridge
/// sends such a body in chunks, and the last chunk would say that it is complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_of_the_origin_reaches_the_client() {
    for breaks in [false, true] {
        end_an_answer_with_no_length(breaks).await;
    }
}

async fn end_an_answer_with_no_length(breaks: bool) {
    let (go, wait) = watch::channel(false);
    let (origin, _requests) = acting_origin(move |mut sock| {
        let mut wait = wait.clone();
        async move {
            let head = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nhalf";
            let _ = sock.write_all(head).await;
            let _ = wait.wait_for(|sent| *sent).await;
            close(sock, breaks);
        }
    })
    .await;
    with_client(origin, async |mut client, token| {
        let head = ask(&mut client, &request(token, "GET /", "")).await;
        let head = head.to_ascii_lowercase();
        assert!(head.contains("transfer-encoding: chunked"), "{head}");
        assert_eq!(
            read_exactly(&mut client, 9).await,
            b"4\r\nhalf\r\n",
            "a part goes on before the origin is done"
        );
        let _ = go.send(true);
        let end = timeout(STUCK_AFTER, read_to(&mut client, "0\r\n\r\n")).await;
        let end = end.expect("the origin is gone, and the client still waits");
        assert_eq!(end.is_none(), breaks, "the origin breaks off: {breaks}");
    })
    .await;
}

/// An origin that refuses an upload answers whole and closes with bytes unread, which breaks its
/// connection. The client reads late, so most of the answer still waits in the bridge at the break.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_answer_before_a_break_of_the_origin_arrives() {
    const LENGTH: usize = 12 << 20;
    let (origin, _requests) = acting_origin(|mut sock| async move {
        let head = format!("HTTP/1.1 413 Content Too Large\r\nContent-Length: {LENGTH}\r\n\r\n");
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(&vec![7; LENGTH]).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        close(sock, true);
    })
    .await;
    with_client(origin, async |mut client, token| {
        let head = request(token, "POST /", "Content-Length: 67108864\r\n");
        let answer = ask(&mut client, &format!("{head}the start of the upload")).await;
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
        // Longer than an answer with no length waits after a break.
        tokio::time::sleep(Duration::from_secs(4)).await;
        let body = read_exactly(&mut client, LENGTH).await;
        assert!(body.iter().all(|byte| *byte == 7), "the bytes changed");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_that_breaks_before_it_answers_is_an_error_at_once() {
    let (origin, _requests) = acting_origin(|sock| async move { close(sock, true) }).await;
    with_client(origin, async |mut client, token| {
        let asked = Instant::now();
        let answer = ask(&mut client, &request(token, "GET /", "")).await;
        assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(1), "nothing can come: {took:?}");
    })
    .await;
}

/// Such an answer is whole with its head, but the exposer does not know the request. So the bridge must
/// end the stream by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_that_has_no_body_ends_its_stream_at_once() {
    for (method, status) in [
        ("GET /", "304 Not Modified"),
        ("GET /", "204 No Content"),
        ("HEAD /", "200 OK"),
    ] {
        let (ended, mut ends) = unbounded_channel();
        let (origin, _requests) = acting_origin(move |sock| {
            let ended = ended.clone();
            hears_the_end_after(status, sock, ended)
        })
        .await;
        with_client(origin, async |mut client, token| {
            let answer = ask(&mut client, &request(token, method, "")).await;
            assert!(answer.contains(status), "{answer}");
            let is_over = ends.recv().await;
            assert_eq!(is_over, Some(true), "{status}: the stream is still open");
        })
        .await;
    }
}

async fn hears_the_end_after(status: &str, mut sock: TcpStream, ended: UnboundedSender<bool>) {
    let head = format!("HTTP/1.1 {status}\r\n\r\n");
    let _ = sock.write_all(head.as_bytes()).await;
    let mut rest = Vec::new();
    let end = timeout(Duration::from_secs(1), sock.read_to_end(&mut rest)).await;
    close(sock, true);
    let _ = ended.send(end.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_before_the_end_of_an_upload_arrives() {
    let (origin, _requests) = acting_origin(|mut sock| async move {
        let _ = sock
            .write_all(b"HTTP/1.1 413 Content Too Large\r\nContent-Length: 3\r\n\r\nbig")
            .await;
        tokio::time::sleep(STUCK_AFTER).await;
    })
    .await;
    with_client(origin, async |mut client, token| {
        let head = request(token, "POST /", "Content-Length: 67108864\r\n");
        let answer = ask(&mut client, &head).await;
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
        assert_eq!(
            read_exactly(&mut client, 3).await,
            b"big",
            "the client learns why"
        );
    })
    .await;
}

/// The bridge must read a card, so it asks for a plain body. An origin that packs its body in spite
/// of this has its answer passed on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_packed_answer_passes_as_it_is() {
    let answer = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: 4\r\n\r\n\x1f\x8b\x08\xff";
    let (origin, mut requests) = saying(answer).await;
    with_client(origin, async |mut client, token| {
        let extra = "Accept-Encoding: gzip\r\nAccept-Encoding: br\r\n";
        let head = ask(&mut client, &request(token, "GET /", extra)).await;
        assert!(head.contains("Content-Encoding: gzip"), "{head}");
        assert_eq!(
            read_exactly(&mut client, 4).await,
            b"\x1f\x8b\x08\xff",
            "bytes that are no text"
        );
    })
    .await;
    let seen = requests.recv().await.expect("the origin got the request");
    let seen = seen.to_ascii_lowercase();
    let asked: Vec<&str> = seen
        .lines()
        .filter(|line| line.starts_with("accept-encoding"))
        .collect();
    assert_eq!(asked, ["accept-encoding: identity"], "{seen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_origin_gets_the_path_and_the_body_after_a_100() {
    let (origin, mut requests) = acting_origin(|mut sock| async move {
        let mut body = [0; 4];
        let read = sock.read_exact(&mut body).await;
        assert!(read.is_ok() && &body == b"body", "the body of the client");
        let _ = sock.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await;
    })
    .await;
    with_client(origin, async |mut client, token| {
        let extra = "Expect: 100-continue\r\nContent-Length: 4\r\n";
        let head = request(token, "POST http://other.example/p?q=1", extra);
        let interim = ask(&mut client, &head).await;
        assert!(interim.starts_with("HTTP/1.1 100"), "{interim}");
        let answer = ask(&mut client, "body").await;
        assert!(answer.starts_with("HTTP/1.1 204"), "{answer}");
    })
    .await;
    let seen = requests.recv().await.expect("the origin got the request");
    assert!(seen.starts_with("POST /p?q=1 HTTP/1.1\r\n"), "{seen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_head_has_a_limit() {
    let headers = |count: usize| -> String {
        let lines = (0..count).map(|index| format!("X-{index}: 1\r\n"));
        lines.collect()
    };
    let pad = |size: usize| format!("X-Pad: {}\r\n", "a".repeat(size));
    for (name, extra, status) in [
        ("101 headers", headers(101), "204"),
        ("1100 headers", headers(1100), "431"),
        ("65 KiB", pad(65 << 10), "204"),
        ("1 MiB", pad(1 << 20), "431"),
    ] {
        let (origin, _requests) = saying("HTTP/1.1 204 No Content\r\n\r\n").await;
        with_client(origin, async |mut client, token| {
            // The bridge can close before it read all of a head above the limit.
            let _ = client
                .write_all(request(token, "GET /", &extra).as_bytes())
                .await;
            let answer = next_head(&mut client).await;
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {status}")),
                "{name}: {answer}"
            );
        })
        .await;
    }
}

/// How long a client thinks between 2 requests here. hyper ends such a connection after 30 s once the
/// bridge gives it a timer.
const IDLE_LOCAL_CONNECTION: Duration = Duration::from_mins(10);

#[tokio::test]
async fn an_idle_client_keeps_its_connection() {
    // The bridge answers `CONNECT` itself, so no QUIC connection sees the clock jump.
    let (origin, _requests) = saying("").await;
    with_client(origin, async |mut client, token| {
        let head = request(token, "CONNECT other.example:443", "");
        for turn in 0..2 {
            let answer = ask(&mut client, &head).await;
            assert!(answer.starts_with("HTTP/1.1 501"), "{turn}: {answer}");
            let body = r#"{"error":"the bridge is no proxy"}"#;
            assert_eq!(
                read_exactly(&mut client, body.len()).await,
                body.as_bytes(),
                "the reason, in JSON"
            );
            pass(IDLE_LOCAL_CONNECTION).await;
        }
    })
    .await;
}

/// Let `time` pass at once for the timers of the bridge.
async fn pass(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

/// A head that comes byte by byte holds a place as a silent client does, so each byte must not start
/// the time again.
#[tokio::test]
async fn a_slow_first_head_ends_with_the_time_of_a_silent_one() {
    let (origin, _requests) = saying("").await;
    with_client(origin, async |mut client, _token| {
        for byte in b"GET / " {
            let early = timeout(Duration::from_millis(50), client.read_u8()).await;
            assert!(early.is_err(), "the bridge left before the time was over");
            client.write_all(&[*byte]).await.expect("the place is held");
            pass(FIRST_HEAD_WITHIN / 6).await;
        }
        let end = timeout(STUCK_AFTER, client.read_u8()).await;
        assert!(
            end.is_ok_and(|byte| byte.is_err()),
            "the time is over, and the slow client still holds its place"
        );
    })
    .await;
}

/// Any local process can open connections and say nothing. Client 129 must get its answer.
#[tokio::test]
async fn silent_connections_give_their_places_back() {
    let (origin, _requests) = saying("").await;
    let (exposer, ticket) = spawn_exposer(origin, None).await;
    let (consumer_endpoint, shared) = consumer(&ticket).await;
    let (gate, _token) = LocalGate::new(LOCAL_AUTHORITY.to_owned(), false);
    let bridge = bridge_for(&shared, &ticket, gate);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local");
    let address = listener
        .local_addr()
        .expect("a bound listener always has a local socket address");
    let act = async {
        let mut silent = Vec::new();
        for _ in 0..MAX_LOCAL_CONNECTIONS {
            silent.push(TcpStream::connect(address).await.expect("connect local"));
        }
        assert!(!gets_an_answer(address).await, "each place is held");
        pass(FIRST_HEAD_WITHIN).await;
        let mut refused = 0;
        while !gets_an_answer(address).await {
            refused += 1;
            assert!(refused < 50, "silent clients still hold each place");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        () = act => {}
        ended = bridge::accept_loop(&bridge, &listener) => panic!("the bridge ended: {ended:?}"),
    }
    consumer_endpoint.close().await;
    exposer.close().await;
}
