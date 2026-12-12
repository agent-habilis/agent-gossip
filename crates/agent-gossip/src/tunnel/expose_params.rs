//! The a2a exposer: bind an endpoint next to a local A2A server, print the
//! consumer's `agent-gossip a2a connect` command, and raw-proxy each authenticated
//! bi-stream to the origin. Strictly 1:1 — one consumer connection is served at
//! a time; a second is refused until the first disconnects.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures_util::stream::FuturesUnordered;
use habilis_network::iroh::Endpoint;
use habilis_network::iroh::endpoint::{Connection, Incoming, RecvStream, SendStream};
use habilis_network::net;
use habilis_network::protocol::{
    DirectorySelection, LookupOpts, LookupSet, Password, TicketAuth, TicketSecret, ct_eq,
    validate_advertise,
};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use super::a2a_ticket::A2aTicket;
use super::ticket_directory::{TicketAd, spawn_ticket_advertiser};
use super::unpaired::Unpaired;
use super::{A2A_ALPN, A2A_TICKET_LABEL, SECRET_LEN};
use crate::api::directory;

/// Close code for a consumer refused because the 1:1 bridge is already paired.
const BRIDGE_BUSY: u32 = 4;
/// Close code for a stream whose auth token is the raw secret on a passworded
/// ticket (what a directory ad leaks).
const WRONG_PASSWORD: u32 = 3;
/// Close code for a stream whose auth token matches no secret at all.
const BAD_SECRET: u32 = 1;
/// Close code for a connection that sent no auth token in time.
const NOT_AUTHENTICATED: u32 = 2;
/// How long a new connection has to send the token of its first stream.
const AUTH_DEADLINE: Duration = Duration::from_secs(10);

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

    let slot = Slot::default();
    let mut connections = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = endpoint.accept() => {
                let Some(incoming) = accepted else { break };
                connections.push(async {
                    if let Err(error) = serve_connection(incoming, origin, auth, &slot).await {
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

/// The 1:1 pairing, and the connections that did not show a token yet.
#[derive(Default)]
struct Slot {
    paired: AtomicBool,
    unpaired: Unpaired,
}

/// Serve one inbound connection. It takes the 1:1 slot only after the token of its first stream,
/// so a peer with no token cannot hold the slot. A connection that arrives while one is paired
/// is closed with [`BRIDGE_BUSY`]; the slot frees when the paired connection drops.
async fn serve_connection(
    incoming: Incoming,
    origin: &str,
    auth: &TicketAuth,
    slot: &Slot,
) -> Result<()> {
    let connection = incoming.await?;
    if slot.paired.load(Ordering::SeqCst) {
        refuse_busy(&connection);
        return Ok(());
    }
    let mut place = slot.unpaired.enter();
    let first = tokio::select! {
        first = tokio::time::timeout(AUTH_DEADLINE, first_stream(&connection, auth)) => first.ok(),
        _ = &mut place.evicted => None,
    };
    slot.unpaired.leave(place.id());
    let Some(first) = first else {
        connection.close(NOT_AUTHENTICATED.into(), b"no token in time");
        return Ok(());
    };
    let Some(first) = first else {
        return Ok(());
    };
    if slot.paired.swap(true, Ordering::SeqCst) {
        refuse_busy(&connection);
        return Ok(());
    }
    let result = serve_streams(&connection, first, origin, auth).await;
    slot.paired.store(false, Ordering::SeqCst);
    result
}

fn refuse_busy(connection: &Connection) {
    connection.close(BRIDGE_BUSY.into(), b"bridge busy: already paired");
    tracing::info!("refused a second consumer — the 1:1 bridge is already paired");
}

async fn first_stream(connection: &Connection, auth: &TicketAuth) -> Option<Authenticated> {
    let (send, recv) = connection.accept_bi().await.ok()?;
    authenticate(connection, BiStreamHalves { send, recv }, auth).await
}

/// Serve each bi-stream of the paired connection as an independent HTTP flow.
/// Ends when the peer closes the connection (or a bad token closes it).
async fn serve_streams(
    connection: &Connection,
    first: Authenticated,
    origin: &str,
    auth: &TicketAuth,
) -> Result<()> {
    spawn_proxy(first, origin);
    while let Ok((send, recv)) = connection.accept_bi().await {
        let connection = connection.clone();
        let auth = auth.clone();
        let origin = origin.to_owned();
        tokio::spawn(async move {
            let streams = BiStreamHalves { send, recv };
            if let Some(stream) = authenticate(&connection, streams, &auth).await {
                spawn_proxy(stream, &origin);
            }
        });
    }
    Ok(())
}

/// The QUIC bi-stream's two halves.
struct BiStreamHalves {
    send: SendStream,
    recv: RecvStream,
}

/// A stream that showed the token. Only [`authenticate`] builds one.
struct Authenticated(BiStreamHalves);

/// Check the 32-byte token header of one bi-stream. A bad token closes the whole
/// connection (the bearer is poisoned).
async fn authenticate(
    connection: &Connection,
    mut streams: BiStreamHalves,
    auth: &TicketAuth,
) -> Option<Authenticated> {
    let mut token = [0u8; SECRET_LEN];
    streams.recv.read_exact(&mut token).await.ok()?;
    if !ct_eq(&token, auth.token.as_bytes()) {
        let code = if auth.password_protected {
            WRONG_PASSWORD
        } else {
            BAD_SECRET
        };
        connection.close(code.into(), b"bad token");
        return None;
    }
    Some(Authenticated(streams))
}

/// Dial the origin for one authenticated stream and raw-proxy, in its own task.
fn spawn_proxy(Authenticated(streams): Authenticated, origin: &str) {
    let origin = origin.to_owned();
    tokio::spawn(async move {
        match TcpStream::connect(&origin).await {
            Ok(tcp) => raw_proxy(tcp, streams.send, streams.recv).await,
            Err(error) => {
                tracing::debug!(%error, %origin, "connecting to the A2A origin failed");
            }
        }
    });
}

/// Bidirectionally splice the origin TCP stream and the QUIC bi-stream: the
/// consumer's request arrives over QUIC and is written to the origin; the
/// origin's response is read back and written to QUIC. Bytes are untouched —
/// the exposer is fully transparent (SSE and every response stream through).
async fn raw_proxy(origin: TcpStream, mut quic_send: SendStream, mut quic_recv: RecvStream) {
    let (mut origin_read, mut origin_write) = origin.into_split();
    let request = async {
        let _ = tokio::io::copy(&mut quic_recv, &mut origin_write).await;
        let _ = origin_write.shutdown().await;
    };
    let response = async {
        let _ = tokio::io::copy(&mut origin_read, &mut quic_send).await;
        let _ = quic_send.finish();
        // Give the peer time to read the tail before the connection drops — a
        // fast/loopback link can race CONNECTION_CLOSE ahead of the last bytes.
        let _ = tokio::time::timeout(Duration::from_secs(2), quic_send.stopped()).await;
    };
    tokio::join!(request, response);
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
