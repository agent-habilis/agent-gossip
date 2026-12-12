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
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

use super::a2a_ticket::A2aTicket;
use super::card_rewriter::{CardRewriter, find_head_end};
use super::local_gate::{LocalGate, MAX_HEAD_BYTES, Refusal, body_length, refusal_response};
use super::{A2A_ALPN, A2A_TICKET_LABEL};

/// How long the first dial keeps retrying while the exposer's address
/// propagates through the lookups.
const DISCOVERY_DEADLINE: Duration = Duration::from_secs(90);
const RETRY_DELAY: Duration = Duration::from_secs(3);
/// The time a local client has to end a head that it began, and to send its first one.
const HEAD_DEADLINE: Duration = Duration::from_secs(10);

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

/// Local connections that one bridge serves at one time. A next one waits in the backlog of the
/// listener until a place is free.
pub(super) const LOCAL_CONNECTION_CAP: usize = 64;

pub(super) async fn accept_loop(bridge: &Bridge<'_>, listener: &TcpListener) -> Result<()> {
    use futures_util::StreamExt as _;

    let mut flows = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if flows.len() < LOCAL_CONNECTION_CAP => {
                let (tcp, peer) = accepted.context("accepting a local A2A connection failed")?;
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
/// (rewriting the response). Each later request of the connection is screened too.
pub(super) async fn forward_one(bridge: &Bridge<'_>, tcp: TcpStream) -> Result<()> {
    let (client_read, mut client_write) = tcp.into_split();
    let mut requests = LocalRequests::new(client_read, &bridge.gate);
    let opening = tokio::time::timeout(HEAD_DEADLINE, requests.next()).await;
    let opening = opening.unwrap_or(Err(SLOW_HEAD));
    let opening = match opening.and_then(|request| request.ok_or(Refusal("malformed request"))) {
        Ok(opening) => opening,
        Err(refusal) => {
            refuse(&mut client_write, &refusal).await;
            let _ = client_write.shutdown().await;
            return Ok(());
        }
    };
    let connection = bridge.shared.get().await?;
    let (mut send, recv) = connection.open_bi().await?;
    send.write_all(bridge.auth.token.as_bytes())
        .await
        .context("sending the auth token failed")?;
    let upstream = async {
        let refusal = requests.forward(opening, &mut send).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
        refusal
    };
    let response = rewrite_response(recv, &mut client_write, &bridge.local_base);
    let (refusal, ()) = tokio::join!(upstream, response);
    // After the responses, so that the refusal does not split one of them.
    if let Some(refusal) = refusal {
        refuse(&mut client_write, &refusal).await;
    }
    let _ = client_write.shutdown().await;
    Ok(())
}

const SLOW_HEAD: Refusal = Refusal("request head took too long");

async fn refuse(client: &mut OwnedWriteHalf, refusal: &Refusal) {
    tracing::debug!(reason = refusal.0, "a2a bridge refused a local client");
    let _ = client.write_all(&refusal_response(refusal)).await;
}

/// A screened head, ready to forward, and the length of the body that follows it.
struct Request {
    head: String,
    body_length: u64,
}

/// The requests of one local connection, each one screened before its first byte goes out.
struct LocalRequests<'gate> {
    client: OwnedReadHalf,
    gate: &'gate LocalGate,
    /// Bytes read and not yet used: at most one head past [`MAX_HEAD_BYTES`].
    buffer: Vec<u8>,
}

impl<'gate> LocalRequests<'gate> {
    fn new(client: OwnedReadHalf, gate: &'gate LocalGate) -> Self {
        Self {
            client,
            gate,
            buffer: Vec::with_capacity(2048),
        }
    }

    /// Append what the client sends. `false` when it sends no more.
    async fn fill(&mut self) -> bool {
        use tokio::io::AsyncReadExt as _;

        let mut chunk = [0u8; 2048];
        match self.client.read(&mut chunk).await {
            Ok(0) | Err(_) => false,
            Ok(read) => {
                self.buffer.extend_from_slice(&chunk[..read]);
                true
            }
        }
    }

    /// The next screened request, or `None` when the client is done between two requests.
    async fn next(&mut self) -> Result<Option<Request>, Refusal> {
        // Between two requests, a client can be idle for as long as it wants.
        if self.buffer.is_empty() && !self.fill().await {
            return Ok(None);
        }
        let begun = tokio::time::timeout(HEAD_DEADLINE, self.head()).await;
        begun.unwrap_or(Err(SLOW_HEAD))
    }

    /// The request whose head already began to arrive.
    async fn head(&mut self) -> Result<Option<Request>, Refusal> {
        let end = loop {
            if let Some(at) = find_head_end(&self.buffer) {
                break at;
            }
            if self.buffer.len() > MAX_HEAD_BYTES {
                return Err(Refusal("request head too large"));
            }
            if !self.fill().await {
                return Err(Refusal("malformed request"));
            }
        };
        let head = std::str::from_utf8(&self.buffer[..end])
            .map_err(|_| Refusal("request head is not valid utf-8"))?;
        let head = self.gate.screen(head)?;
        let body_length = body_length(&head)?;
        self.buffer.drain(..end + 4);
        Ok(Some(Request { head, body_length }))
    }

    /// Send `request` and each request after it. Returns why it stopped, when the gate refused
    /// a later one.
    async fn forward(&mut self, request: Request, send: &mut SendStream) -> Option<Refusal> {
        let mut request = request;
        loop {
            send.write_all(request.head.as_bytes()).await.ok()?;
            self.forward_body(request.body_length, send).await?;
            match self.next().await {
                Ok(next) => request = next?,
                Err(refusal) => return Some(refusal),
            }
        }
    }

    /// Copy `length` body bytes. `None` when either side ends first.
    async fn forward_body(&mut self, length: u64, send: &mut SendStream) -> Option<()> {
        let mut left = length;
        while left > 0 {
            if self.buffer.is_empty() && !self.fill().await {
                return None;
            }
            let take =
                usize::try_from(left).map_or(self.buffer.len(), |left| left.min(self.buffer.len()));
            send.write_all(&self.buffer[..take]).await.ok()?;
            self.buffer.drain(..take);
            left -= take as u64;
        }
        Some(())
    }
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
