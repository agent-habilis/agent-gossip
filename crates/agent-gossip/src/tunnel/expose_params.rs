//! The a2a exposer: bind an endpoint next to a local A2A server, print the
//! consumer's `agent-gossip a2a connect` command, and raw-proxy each authenticated
//! bi-stream to the origin. Strictly 1:1 — one consumer connection is served at
//! a time; a second is refused until the first disconnects.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::stream::FuturesUnordered;
use habilis_network::iroh::Endpoint;
use habilis_network::iroh::endpoint::{Connection, Incoming, RecvStream, SendStream};
use habilis_network::net;
use habilis_network::protocol::{
    DirectorySelection, LookupOpts, LookupSet, Password, TicketAuth, TicketSecret, ct_eq,
    validate_advertise,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedReadHalf;

use super::a2a_ticket::A2aTicket;
use super::answer_head::AnswerHead;
use super::ticket_directory::{TicketAd, spawn_ticket_advertiser};
use super::{A2A_ALPN, A2A_TICKET_LABEL, SECRET_LEN};
use crate::api::directory;

/// Close code for a consumer refused because the 1:1 bridge is already paired.
const BRIDGE_BUSY: u32 = 4;
/// Close code for a stream whose auth token is the raw secret on a passworded
/// ticket (what a directory ad leaks).
const WRONG_PASSWORD: u32 = 3;
/// Close code for a stream whose auth token matches no secret at all.
const BAD_SECRET: u32 = 1;
/// Reset code of a stream whose origin failed before the end of its answer. A
/// body with no length ends with its stream, so a clean end would hide it. It
/// is the code of 1 stream, and [`BAD_SECRET`] is one of the whole connection.
const ORIGIN_BROKE_OFF: u32 = 1;

/// The a2a bridge's target + lookup/advertise/output configuration — grouped
/// (matching the api's `*Config` structs) since `expose` is a single
/// CLI operation with no environment handles to keep separate.
pub(crate) struct ExposeParams<'caller> {
    pub(crate) to: &'caller str,
    pub(crate) flags: LookupSet,
    pub(crate) advertise: DirectorySelection,
    pub(crate) loopback: bool,
    pub(crate) password: Option<Password>,
}

/// Exposer: forward a local `http://` A2A origin to a single peer over the
/// mesh. Prints the consumer's `agent-gossip a2a connect` command on stdout.
///
/// `loopback` (a hidden test flag) forces loopback-only lookups so two agents
/// on one machine bridge hermetically off the ticket's direct address, with no
/// mDNS/DHT/relay.
///
/// # Errors
/// A `--to` that is not a plain `http://` URL, `--advertise` on an unreachable
/// (loopback) config, or endpoint bind / discovery-config failures.
pub(crate) async fn expose(params: ExposeParams<'_>) -> Result<()> {
    let ExposeParams {
        to,
        flags,
        advertise,
        loopback,
        password,
    } = params;
    let origin = parse_origin(to)?;
    // A bridge is a network transfer: default (no lookup flag) is the all-on
    // public preset; naming a granular flag restricts to it. `--loopback` is the
    // hermetic same-machine override.
    let lookups = if loopback {
        LookupOpts::loopback()
    } else {
        directory::resolve_lookups_or_public(true, flags)
    };
    validate_advertise(&advertise, &lookups)?;
    let (endpoint, ticket, auth) = bind(lookups.clone(), password.as_ref()).await?;
    let _advertiser = match advertise.directory() {
        Some(directory) => {
            let ad = TicketAd {
                ticket: ticket.encode(),
                label: Some(format!("a2a {origin}")),
            };
            Some(spawn_ticket_advertiser(directory, lookups, &ad)?)
        }
        None => None,
    };
    super::announce::announce(
        &format!("A2A {origin} → gossip"),
        &format!("agent-gossip a2a connect {}", ticket.encode()),
    );
    serve(&endpoint, &origin, &auth).await;
    endpoint.close().await;
    Ok(())
}

/// Serve every consumer that dials `endpoint`, until the endpoint closes.
pub(super) async fn serve(endpoint: &Endpoint, origin: &str, auth: &TicketAuth) {
    use futures_util::StreamExt as _;

    let paired = AtomicBool::new(false);
    let mut connections = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = endpoint.accept() => {
                let Some(incoming) = accepted else { break };
                connections.push(async {
                    if let Err(error) = serve_connection(incoming, origin, auth, &paired).await {
                        tracing::debug!(%error, "a2a bridge connection ended");
                    }
                });
            }
            Some(()) = connections.next() => {}
        }
    }
}

/// Bind the exposer endpoint and mint its ticket + the auth token each stream
/// header must carry (the raw secret, or its Argon2id stretch when passworded).
pub(super) async fn bind(
    lookups: LookupOpts,
    password: Option<&Password>,
) -> Result<(Endpoint, A2aTicket, TicketAuth)> {
    // `TransportHandles::default()` — IP and relay only. This is the A2A
    // binding's own endpoint, separate from the mesh's; the mesh's custom
    // transports belong to that one.
    let endpoint = net::build_endpoint(
        &lookups,
        None,
        None,
        vec![A2A_ALPN.to_vec()],
        net::TransportHandles::default(),
    )
    .await?;
    if !lookups.is_loopback() {
        super::wait_online::wait_online(&endpoint).await;
    }
    let secret = TicketSecret::from(rand::random::<[u8; 32]>());
    let auth = TicketAuth::derive(&secret, password, A2A_TICKET_LABEL);
    let ticket = A2aTicket {
        address: net::endpoint_address(&endpoint),
        secret,
        lookups,
        password: auth.password_protected,
    };
    Ok((endpoint, ticket, auth))
}

/// Serve one inbound connection, holding the 1:1 slot for its lifetime. A
/// second connection arriving while one is paired is closed immediately with
/// [`BRIDGE_BUSY`]; the slot frees when the paired connection drops so a
/// reconnect can re-pair.
async fn serve_connection(
    incoming: Incoming,
    origin: &str,
    auth: &TicketAuth,
    paired: &AtomicBool,
) -> Result<()> {
    let connection = incoming.await?;
    if paired.swap(true, Ordering::SeqCst) {
        connection.close(BRIDGE_BUSY.into(), b"bridge busy: already paired");
        tracing::info!("refused a second consumer — the 1:1 bridge is already paired");
        return Ok(());
    }
    let result = serve_streams(&connection, origin, auth).await;
    paired.store(false, Ordering::SeqCst);
    result
}

/// Serve each bi-stream of the paired connection as an independent HTTP flow.
/// Ends when the peer closes the connection (or a bad token closes it).
async fn serve_streams(connection: &Connection, origin: &str, auth: &TicketAuth) -> Result<()> {
    while let Ok((send, recv)) = connection.accept_bi().await {
        let connection = connection.clone();
        let auth = auth.clone();
        let origin = origin.to_owned();
        tokio::spawn(async move {
            if let Err(error) =
                serve_stream(&connection, BiStreamHalves { send, recv }, &auth, &origin).await
            {
                tracing::debug!(%error, "a2a bridge stream ended");
            }
        });
    }
    Ok(())
}

/// The QUIC bi-stream's two halves — grouped so `serve_stream` stays within
/// the argument budget alongside its connection/auth/origin params.
struct BiStreamHalves {
    send: SendStream,
    recv: RecvStream,
}

/// Authenticate one bi-stream by its 32-byte token header, dial the origin, and
/// raw-proxy. A bad token closes the whole connection (the bearer is poisoned).
async fn serve_stream(
    connection: &Connection,
    streams: BiStreamHalves,
    auth: &TicketAuth,
    origin: &str,
) -> Result<()> {
    let BiStreamHalves { send, mut recv } = streams;
    let mut token = [0u8; SECRET_LEN];
    if recv.read_exact(&mut token).await.is_err() {
        return Ok(());
    }
    if !ct_eq(&token, auth.token.as_bytes()) {
        let code = if auth.password_protected {
            WRONG_PASSWORD
        } else {
            BAD_SECRET
        };
        connection.close(code.into(), b"bad token");
        return Ok(());
    }
    let tcp = TcpStream::connect(origin)
        .await
        .with_context(|| format!("connecting to the A2A origin {origin} failed"))?;
    raw_proxy(tcp, send, recv).await;
    Ok(())
}

/// How long the last bytes of one side can take to reach the other side after the answer is over. A
/// side that reads nothing must not hold the stream for longer. An upload that goes on after the whole
/// answer arrived gets this time too, because the origin has nothing more to say.
const LAST_BYTES: Duration = Duration::from_secs(2);

/// Bidirectionally splice the origin TCP stream and the QUIC bi-stream: the
/// consumer's request arrives over QUIC and is written to the origin; the
/// origin's response is read back and written to QUIC. Bytes are untouched —
/// the exposer is fully transparent (SSE and every response stream through).
async fn raw_proxy(origin: TcpStream, mut quic_send: SendStream, mut quic_recv: RecvStream) {
    let (mut origin_read, mut origin_write) = origin.into_split();
    // An origin with nothing to say never writes, so no write can tell that the consumer is gone.
    let nobody_reads = quic_send.stopped();
    let overdue = async {
        let _ = nobody_reads.await;
        tokio::time::sleep(LAST_BYTES).await;
    };
    let request = async {
        let _ = tokio::io::copy(&mut quic_recv, &mut origin_write).await;
        let _ = origin_write.shutdown().await;
    };
    let response = async {
        let hides_a_break = copy_answer(&mut origin_read, &mut quic_send).await;
        if !hides_a_break {
            let _ = quic_send.finish();
        }
        // The end of the connection, and a reset, drop the bytes that the consumer did not read yet.
        let _ = tokio::time::timeout(LAST_BYTES, quic_send.stopped()).await;
        if hides_a_break {
            let _ = quic_send.reset(ORIGIN_BROKE_OFF.into());
        }
    };
    tokio::select! {
        ((), ()) = async { tokio::join!(request, response) } => {}
        () = overdue => {}
    }
}

/// Copy the answer as it is, and tell whether the origin broke off where the consumer cannot see it. A
/// consumer that knows the length, or reads chunks, sees by itself that a part is missing. So it gets a
/// clean end after each byte, at its own speed: an origin that refuses an upload breaks off after a whole
/// answer.
async fn copy_answer(origin: &mut OwnedReadHalf, consumer: &mut SendStream) -> bool {
    let mut head = AnswerHead::default();
    let mut buffer = vec![0; 8 * 1024];
    let shows_its_end = loop {
        let count = match origin.read(&mut buffer).await {
            Ok(0) => return false,
            Ok(count) => count,
            Err(_) => return !head.is_cut(),
        };
        let read = &buffer[..count];
        if consumer.write_all(read).await.is_err() {
            return true;
        }
        if let Some(shows) = head.take(read) {
            break shows;
        }
    };
    drop((head, buffer));
    let copied = tokio::io::copy(origin, consumer).await;
    copied.is_err() && !shows_its_end
}

/// Validate and normalize `--to` into a `host:port` the exposer dials. Requires
/// a plain `http://` origin (https / path-prefixed origins are out of scope);
/// any path is dropped, since the exposer forwards raw TCP and the client's own
/// requests carry their paths.
fn parse_origin(to: &str) -> Result<String> {
    let rest = to.strip_prefix("http://").ok_or_else(|| {
        if to.starts_with("https://") {
            anyhow!(
                "https origins are out of scope — the a2a bridge forwards to a plain http:// origin"
            )
        } else {
            anyhow!("--to must be an http:// URL, e.g. http://127.0.0.1:9999")
        }
    })?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if authority.is_empty() {
        bail!("--to is missing a host, e.g. http://127.0.0.1:9999");
    }
    // A2A servers name a port; default to 80 only when one is omitted.
    if authority.contains(':') {
        Ok(authority.to_owned())
    } else {
        Ok(format!("{authority}:80"))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use habilis_network::iroh::Endpoint;
    use habilis_network::iroh::endpoint::{Connection, RecvStream, SendStream};
    use habilis_network::protocol::LookupOpts;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::task::JoinHandle;
    use tokio::time::timeout;

    use crate::tunnel::tests as fixtures;

    /// How long the end of 1 side can take on loopback to reach the other side.
    const STUCK_AFTER: Duration = Duration::from_secs(5);

    /// 1 stream through the exposer: the ends of the consumer and of the origin, and the splice between.
    struct Spliced {
        send: SendStream,
        recv: RecvStream,
        origin: TcpStream,
        splice: JoinHandle<()>,
        /// The bridge holds its connection for as long as it runs. With no handle left, a dropped stream
        /// would close the whole connection.
        _open: (Connection, [Endpoint; 2]),
    }

    async fn spliced() -> Spliced {
        let lookups = LookupOpts::loopback();
        let bound = super::bind(lookups, None).await;
        let (exposer, ticket, _) =
            bound.expect("a loopback endpoint needs no network, so the bind cannot fail");
        let (consumer_endpoint, shared) = fixtures::consumer(&ticket).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind local");
        let address = listener
            .local_addr()
            .expect("a bound listener always has a local socket address");
        let accepting = exposer.clone();
        let accepted = tokio::spawn(async move {
            let incoming = accepting.accept().await.expect("the consumer dials");
            incoming.await.expect("the handshake is on loopback")
        });
        let dialed = shared.get().await.expect("the exposer listens on loopback");
        let served = accepted.await.expect("the accept task does not panic");
        let (mut send, recv) = dialed.open_bi().await.expect("the connection is new");
        send.write_all(b"ask")
            .await
            .expect("the first bytes open the stream for the exposer");
        let (serve_send, serve_recv) = served.accept_bi().await.expect("the stream has bytes");
        let tcp = TcpStream::connect(address).await.expect("connect local");
        let (mut origin, _) = listener.accept().await.expect("accept the exposer");
        let splice = tokio::spawn(async move {
            super::raw_proxy(tcp, serve_send, serve_recv).await;
            drop(served);
        });
        let mut asked = [0; 3];
        origin
            .read_exact(&mut asked)
            .await
            .expect("the request reaches the origin");
        Spliced {
            send,
            recv,
            origin,
            splice,
            _open: (dialed, [exposer, consumer_endpoint]),
        }
    }

    /// An origin that has nothing to say, such as a quiet event stream, never writes. So the exposer
    /// must hear from the consumer that nobody reads the answer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_consumer_that_leaves_ends_the_stream() {
        for origin_ends_too in [true, false] {
            let Spliced {
                send,
                recv,
                mut origin,
                splice,
                _open,
            } = spliced().await;
            drop((send, recv));
            let mut rest = Vec::new();
            timeout(STUCK_AFTER, origin.read_to_end(&mut rest))
                .await
                .expect("the origin hears the end of the request")
                .expect("the exposer closes its write side");
            let quiet_origin = (!origin_ends_too).then_some(origin);
            assert!(
                timeout(STUCK_AFTER, splice).await.is_ok(),
                "nobody reads the answer, and the exposer holds its connection to the origin \
                 (the origin closes: {origin_ends_too})"
            );
            drop(quiet_origin);
        }
    }

    /// The origin did not read yet when the consumer leaves, as with a client that sends its last
    /// frame and closes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_last_bytes_of_a_consumer_that_leaves_arrive() {
        let Spliced {
            mut send,
            recv,
            mut origin,
            splice: _splice,
            _open,
        } = spliced().await;
        send.write_all(&more_than_a_socket_holds())
            .await
            .expect("the window of the stream is larger");
        drop((send, recv));
        tokio::time::sleep(super::LAST_BYTES / 4).await;
        let mut rest = Vec::new();
        timeout(STUCK_AFTER, origin.read_to_end(&mut rest))
            .await
            .expect("the origin hears the end of the request")
            .expect("the exposer closes its write side");
        assert_eq!(
            rest.len(),
            more_than_a_socket_holds().len(),
            "the exposer dropped bytes that the consumer had sent"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_origin_that_reads_nothing_holds_no_stream_after_the_consumer() {
        let Spliced {
            mut send,
            recv,
            origin,
            splice,
            _open,
        } = spliced().await;
        send.write_all(&more_than_a_socket_holds())
            .await
            .expect("the window of the stream is larger");
        drop((send, recv));
        assert!(
            timeout(STUCK_AFTER, splice).await.is_ok(),
            "each such stream takes 1 of the 100 places of the connection"
        );
        drop(origin);
    }

    fn more_than_a_socket_holds() -> Vec<u8> {
        vec![7; 12 << 20]
    }

    /// A body with no length ends with its connection, so only the end of the stream can tell a
    /// complete answer from a part of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_that_breaks_off_does_not_look_complete() {
        const NO_LENGTH: &[u8] = b"HTTP/1.1 200 OK\r\n\r\nhalf";
        const LENGTH: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\n\r\nhalf";
        for (part, breaks, is_reset, within) in [
            (NO_LENGTH, false, false, STUCK_AFTER),
            (NO_LENGTH, true, true, STUCK_AFTER),
            // The consumer counts, so it needs no reset, and it hears of the end at once.
            (LENGTH, true, false, super::LAST_BYTES / 2),
        ] {
            let Spliced {
                send,
                mut recv,
                mut origin,
                splice,
                _open,
            } = spliced().await;
            origin
                .write_all(part)
                .await
                .expect("the exposer reads the answer");
            let mut half = vec![0; part.len()];
            recv.read_exact(&mut half)
                .await
                .expect("the first half passes");
            assert_eq!(half, part, "the exposer changes no byte");
            fixtures::close(origin, breaks);
            let end = timeout(within, recv.read_to_end(8)).await;
            let end = end.expect("the end of the origin reaches the consumer");
            assert_eq!(
                end.is_err(),
                is_reset,
                "the origin breaks: {breaks}, {end:?}"
            );
            drop(send);
            splice.abort();
        }
    }

    /// The exposer looks at the head, and it must hold back no byte for that.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn each_byte_of_a_head_goes_out_as_it_arrives() {
        let Spliced {
            send: _send,
            mut recv,
            mut origin,
            splice,
            _open,
        } = spliced().await;
        for sent in b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok" {
            origin
                .write_all(&[*sent])
                .await
                .expect("the exposer reads the answer");
            let mut got = [0];
            timeout(STUCK_AFTER, recv.read_exact(&mut got))
                .await
                .expect("the byte goes out before the next one comes")
                .expect("the stream is open");
            assert_eq!(got, [*sent], "the exposer changes no byte");
        }
        splice.abort();
    }

    /// An origin that refuses an upload answers and closes with bytes unread, which breaks the
    /// connection. The exposer does not know that the answer was whole, but its bytes must arrive.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_bytes_before_a_break_arrive() {
        let Spliced {
            send,
            mut recv,
            mut origin,
            splice,
            _open,
        } = spliced().await;
        origin
            .write_all(b"whole")
            .await
            .expect("the exposer reads the answer");
        // The break must come after the exposer read the answer, and the consumer reads after both.
        tokio::time::sleep(super::LAST_BYTES / 4).await;
        fixtures::close(origin, true);
        tokio::time::sleep(super::LAST_BYTES / 4).await;
        let mut answer = [0; 5];
        let read = recv.read_exact(&mut answer).await;
        assert!(read.is_ok(), "the reset dropped the answer: {read:?}");
        assert_eq!(&answer, b"whole", "the exposer changes no byte");
        drop((send, recv));
        assert!(
            timeout(super::LAST_BYTES / 2, splice).await.is_ok(),
            "the consumer has all it wants, so the exposer waits for nothing"
        );
    }

    const HTTP: &str = "http://";
    const TCP: &str = "tcp://";

    #[test]
    fn parses_a_plain_http_origin() {
        assert_eq!(
            super::parse_origin(&format!("{HTTP}127.0.0.1:9999"))
                .expect("the test origin is well formed"),
            "127.0.0.1:9999",
            "a plain http origin keeps its host and port"
        );
    }

    #[test]
    fn drops_the_path_from_the_origin() {
        assert_eq!(
            super::parse_origin(&format!("{HTTP}127.0.0.1:9999/a2a/v1"))
                .expect("the test origin is well formed"),
            "127.0.0.1:9999",
            "the origin is host and port only, so a leftover path would break the dial"
        );
    }

    #[test]
    fn defaults_the_port_when_omitted() {
        assert_eq!(
            super::parse_origin(&format!("{HTTP}example.test"))
                .expect("the test origin is well formed"),
            "example.test:80",
            "an omitted port defaults to 80"
        );
    }

    #[test]
    fn rejects_https_with_a_clear_message() {
        let error = super::parse_origin("https://127.0.0.1:9999")
            .expect_err("the test origin is refused")
            .to_string();
        assert!(
            error.contains("https origins are out of scope"),
            "got: {error}"
        );
    }

    #[test]
    fn rejects_a_non_http_scheme() {
        assert!(
            super::parse_origin("127.0.0.1:9999").is_err(),
            "an origin without a scheme is rejected"
        );
        assert!(
            super::parse_origin(&format!("{TCP}127.0.0.1:9999")).is_err(),
            "a tcp origin is rejected"
        );
    }
}
