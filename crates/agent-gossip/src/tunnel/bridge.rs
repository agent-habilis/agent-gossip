//! The a2a consumer: bind a local `127.0.0.1:PORT` an unmodified A2A client
//! points at, and forward each accepted connection over one shared QUIC
//! connection to the exposer — rewriting the Agent Card's URLs on the way back.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use futures_util::stream::FuturesUnordered;
use habilis_network::iroh::endpoint::{Connection, RecvStream, SendStream};
use habilis_network::iroh::{Endpoint, EndpointAddr};
use habilis_network::net::{add_peer_addr, address_book, build_peer_endpoint};
use habilis_network::protocol::{Password, TicketAuth};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

use super::a2a_ticket::A2aTicket;
use super::card_rewriter::{CardRewriter, find_head_end};
use super::local_gate::{LocalGate, MAX_HEAD_BYTES, Refusal, refusal_response};
use super::{A2A_ALPN, A2A_TICKET_LABEL};

/// How long the first dial keeps retrying while the exposer's address
/// propagates through the lookups.
const DISCOVERY_DEADLINE: Duration = Duration::from_secs(90);
const RETRY_DELAY: Duration = Duration::from_secs(3);

/// Cap on the local connections of 1 bridge. QUIC lets 100 of them have an open stream, and the
/// others wait in line. At the cap the new one is closed, because an old one can be in use.
pub(super) const MAX_LOCAL_CONNECTIONS: usize = 128;

/// Consumer: redeem `ticket`, bind a local A2A endpoint, and bridge it to the
/// exposer. `local_port` is the port to bind (ephemeral when `None`).
///
/// # Errors
/// A malformed ticket, a password mismatch with the ticket, or failure to bind
/// the local listener / accept.
pub(crate) async fn connect(
    ticket: &str,
    local_port: Option<u16>,
    password: Option<Password>,
    anonymous: bool,
) -> Result<()> {
    let ticket = A2aTicket::decode(ticket)?;
    match (&password, ticket.password) {
        (None, true) => bail!("this ticket is password-protected — pass --password=<pw>"),
        (Some(_), false) => bail!("this ticket has no password — drop --password"),
        _ => {}
    }
    let endpoint = build_peer_endpoint(&ticket.lookups).await?;
    add_peer_addr(&address_book(&endpoint), ticket.address.clone());
    let bind_addr = format!("127.0.0.1:{}", local_port.unwrap_or(0));
    let listener = TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("binding the local A2A port {bind_addr} failed"))?;
    let port = listener.local_addr()?.port();
    let authority = format!("127.0.0.1:{port}");
    let local_base = format!("http://{authority}");
    let (gate, token) = LocalGate::new(authority, anonymous);
    tracing::info!("a2a bridge listening on {local_base}");
    println!("{local_base}");
    // Second line, so a script reading the URL still reads one line.
    match token.as_deref() {
        Some(token) => println!("token: {token}"),
        None => println!("token: none (--allow-anonymous)"),
    }
    let shared = SharedConnection::new(endpoint.clone(), ticket.address.clone());
    let bridge = Bridge::new(
        &ticket,
        password.as_ref(),
        &shared,
        LocalSide {
            base: local_base,
            gate,
        },
    );
    let result = accept_loop(&bridge, &listener).await;
    endpoint.close().await;
    result
}

/// Everything one accepted local connection needs, fixed for the life of the
/// `a2a connect` invocation.
pub(super) struct Bridge<'shared> {
    shared: &'shared SharedConnection,
    auth: TicketAuth,
    local_base: String,
    gate: LocalGate,
}

/// What the bridge serves on its local side: the base URL clients reach it at,
/// and the gate that screens them.
pub(super) struct LocalSide {
    pub(super) base: String,
    pub(super) gate: LocalGate,
}

impl<'shared> Bridge<'shared> {
    /// The only way to build a `Bridge`: the auth is derived here from the
    /// ticket the bridge connects with, so it cannot belong to another ticket.
    pub(super) fn new(
        ticket: &A2aTicket,
        password: Option<&Password>,
        shared: &'shared SharedConnection,
        local: LocalSide,
    ) -> Self {
        Self {
            shared,
            auth: TicketAuth::derive(&ticket.secret, password, A2A_TICKET_LABEL),
            local_base: local.base,
            gate: local.gate,
        }
    }
}

pub(super) async fn accept_loop(bridge: &Bridge<'_>, listener: &TcpListener) -> Result<()> {
    use futures_util::StreamExt as _;

    let mut flows = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (tcp, peer) = accepted.context("accepting a local A2A connection failed")?;
                if flows.len() == MAX_LOCAL_CONNECTIONS {
                    tracing::warn!(%peer, "a2a bridge is full: closed a new local connection");
                    continue;
                }
                flows.push(async move {
                    if let Err(error) = forward_one(bridge, tcp).await {
                        tracing::debug!(%error, %peer, "a2a bridge connection ended");
                    }
                });
            }
            Some(()) = flows.next() => {}
        }
    }
}

/// Screen the local client's opening request, then open a bi-stream on the
/// shared connection, present the auth token, and proxy the connection over it
/// (rewriting the response).
///
/// Screening only the first request of a connection is enough: a client that
/// fails it is answered and dropped, so it never reaches a second.
pub(super) async fn forward_one(bridge: &Bridge<'_>, tcp: TcpStream) -> Result<()> {
    let mut tcp = tcp;
    let opening = match screen_opening_request(&mut tcp, &bridge.gate).await {
        Ok(opening) => opening,
        Err(refusal) => {
            tracing::debug!(reason = refusal.0, "a2a bridge refused a local client");
            let _ = tcp.write_all(&refusal_response(&refusal)).await;
            let _ = tcp.shutdown().await;
            return Ok(());
        }
    };
    let connection = bridge.shared.get().await?;
    let (mut send, recv) = connection.open_bi().await?;
    send.write_all(bridge.auth.token.as_bytes())
        .await
        .context("sending the auth token failed")?;
    send.write_all(&opening)
        .await
        .context("forwarding the screened request failed")?;
    rewriting_proxy(tcp, send, recv, &bridge.local_base).await;
    Ok(())
}

/// Read the client's first request head, screen it, and return the bytes to
/// forward: the screened head plus whatever body bytes arrived with it.
async fn screen_opening_request(tcp: &mut TcpStream, gate: &LocalGate) -> Result<Vec<u8>, Refusal> {
    use tokio::io::AsyncReadExt as _;

    let mut buffer = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(screened) = screen_head(&buffer, gate) {
            return screened;
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err(Refusal("request head too large"));
        }
        match tcp.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(Refusal("malformed request")),
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
}

/// The bytes to forward for the request that `buffer` starts, or `None` while the blank line that
/// ends its head has not arrived.
fn screen_head(buffer: &[u8], gate: &LocalGate) -> Option<Result<Vec<u8>, Refusal>> {
    let end = find_head_end(buffer)?;
    let screened = std::str::from_utf8(&buffer[..end])
        .map_err(|_| Refusal("request head is not valid utf-8"))
        .and_then(|head| gate.screen(head));
    Some(screened.map(|head| {
        let mut out = head.into_bytes();
        out.extend_from_slice(&buffer[end + 4..]);
        out
    }))
}

/// Splice the local client and the QUIC bi-stream: the client's request is
/// written to QUIC untouched; the response is streamed back through the
/// [`CardRewriter`], which rewrites only Agent Card URLs and passes everything
/// else (SSE, task results) byte-for-byte.
async fn rewriting_proxy(
    client: TcpStream,
    mut quic_send: SendStream,
    quic_recv: RecvStream,
    local_base: &str,
) {
    let (mut client_read, mut client_write) = client.into_split();
    let request = async {
        let _ = tokio::io::copy(&mut client_read, &mut quic_send).await;
        let _ = quic_send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), quic_send.stopped()).await;
    };
    let response = rewrite_response(quic_recv, &mut client_write, local_base);
    tokio::join!(request, response);
    let _ = client_write.shutdown().await;
}

/// Read the response side of the bi-stream, feed it through the rewriter, and
/// write the (possibly rewritten) bytes to the client until EOF.
async fn rewrite_response<Writer>(
    mut quic_recv: RecvStream,
    client_write: &mut Writer,
    local_base: &str,
) where
    Writer: AsyncWriteExt + Unpin,
{
    let mut rewriter = CardRewriter::new(local_base.to_owned());
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match quic_recv.read(&mut buffer).await {
            // `Ok(None)` is a clean end of stream; a read error ends it too.
            Ok(None) | Err(_) => break,
            Ok(Some(read)) => {
                let out = rewriter.feed(&buffer[..read]);
                if !out.is_empty() && client_write.write_all(&out).await.is_err() {
                    return;
                }
            }
        }
    }
    let tail = rewriter.finish();
    if !tail.is_empty() {
        let _ = client_write.write_all(&tail).await;
    }
}

/// A lazily-dialed, self-healing QUIC connection shared across every local flow
/// of one `a2a connect` invocation, so all HTTP connections multiplex over a
/// single QUIC connection (the 1:1 pairing the exposer enforces).
pub(super) struct SharedConnection {
    endpoint: Endpoint,
    address: EndpointAddr,
    connection: Mutex<Option<Connection>>,
}

impl SharedConnection {
    pub(super) fn new(endpoint: Endpoint, address: EndpointAddr) -> Self {
        Self {
            endpoint,
            address,
            connection: Mutex::new(None),
        }
    }

    /// The shared connection, dialing (or redialing after a close) as needed.
    /// The dial retries until [`DISCOVERY_DEADLINE`] so an exposer whose address
    /// is still propagating is waited for, not failed on.
    pub(super) async fn get(&self) -> Result<Connection> {
        let mut guard = self.connection.lock().await;
        if let Some(connection) = guard.as_ref()
            && connection.close_reason().is_none()
        {
            return Ok(connection.clone());
        }
        let started = Instant::now();
        let connection = loop {
            match self.endpoint.connect(self.address.clone(), A2A_ALPN).await {
                Ok(connection) => break connection,
                Err(error) if started.elapsed() < DISCOVERY_DEADLINE => {
                    tracing::debug!(%error, "a2a dial retrying while the address propagates");
                    tokio::time::sleep(RETRY_DELAY).await;
                }
                Err(error) => bail!("connecting to the a2a exposer failed: {error}"),
            }
        };
        *guard = Some(connection.clone());
        Ok(connection)
    }
}

#[cfg(test)]
mod properties {
    use arbitrary::{Result, Unstructured};
    use habilis_network_property::Property;

    use crate::property_input;
    use crate::tunnel::card_rewriter;
    use crate::tunnel::local_gate::{LocalGate, Refusal, TOKEN_HEADER};

    type Screened = std::result::Result<Vec<u8>, Refusal>;

    const AUTHORITY: &str = "127.0.0.1:7777";

    fn head(input: &mut Unstructured<'_>, token: &str) -> Result<String> {
        let lines = [
            format!("Host: {AUTHORITY}"),
            "Host: localhost:7777".to_owned(),
            "Host: evil.example".to_owned(),
            "Origin: https://evil.example".to_owned(),
            format!("{TOKEN_HEADER}: {token}"),
            "Content-Length: 2".to_owned(),
        ];
        let mut head = "POST /message HTTP/1.1".to_owned();
        // 3 of 4 heads start as a client sends them, so that enough heads pass the gate.
        if input.int_in_range(0_u8..=3)? > 0 {
            head = format!("{head}\r\nHost: {AUTHORITY}\r\n{TOKEN_HEADER}: {token}");
        }
        for _ in 0..input.int_in_range(0_u8..=2)? {
            head.push_str("\r\n");
            head.push_str(input.choose(&lines)?);
        }
        if input.arbitrary()? {
            return Ok(head);
        }
        property_input::near(input, &head)
    }

    /// The answer for a read that holds all but the last `tail` bytes.
    fn without_tail(whole: &Screened, tail: usize) -> Screened {
        match whole {
            Ok(out) => Ok(out[..out.len() - tail].to_vec()),
            Err(refusal) => Err(Refusal(refusal.0)),
        }
    }

    fn check_each_split(request: &[u8], end: usize, gate: &LocalGate, whole: &Screened) {
        for split in 0..=request.len() {
            let part = super::screen_head(&request[..split], gate);
            if split < end {
                assert!(part.is_none(), "an answer before the head ends at {split}");
                continue;
            }
            let part = part.expect("this split is past the blank line");
            let expected = without_tail(whole, request.len() - split);
            assert_eq!(part, expected, "split at byte {split}");
        }
    }

    fn header_names(forwarded: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(forwarded);
        let mut names = Vec::new();
        for line in text.split("\r\n").skip(1) {
            if line.is_empty() {
                break;
            }
            if let Some((name, _)) = line.split_once(':') {
                names.push(name.trim().to_ascii_lowercase());
            }
        }
        names
    }

    /// The read loop sees the request in parts, so each split must give the same answer. No head
    /// that the gate accepts has an `Origin`: the gate refuses each head with one.
    #[test]
    fn prop_a_screened_head_has_no_token_and_no_origin_at_each_split() {
        let (mut forwarded_heads, mut with_token) = (0_u32, 0_u32);
        Property::new(4096).check(|input| {
            let (gate, token) = LocalGate::new(AUTHORITY.to_owned(), input.arbitrary()?);
            let mut request = head(input, token.as_deref().unwrap_or("none"))?.into_bytes();
            request.extend_from_slice(b"\r\n\r\nhi");
            let end = card_rewriter::find_head_end(&request)
                .expect("each case adds the end of the head")
                + 4;

            let whole =
                super::screen_head(&request, &gate).expect("the request holds a blank line");
            check_each_split(&request, end, &gate, &whole);
            if let Ok(forwarded) = whole {
                forwarded_heads += 1;
                let sent = header_names(&request);
                with_token += u32::from(sent.iter().any(|name| name == TOKEN_HEADER));
                let names = header_names(&forwarded);
                let secret = |name: &String| name == "origin" || name == TOKEN_HEADER;
                assert!(!names.iter().any(secret), "a header passed: {names:?}");
            }
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(
            forwarded_heads >= floor,
            "too few heads passed: {forwarded_heads}"
        );
        assert!(
            with_token >= floor,
            "too few of them had the token: {with_token}"
        );
    }
}
