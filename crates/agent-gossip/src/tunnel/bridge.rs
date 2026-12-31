//! The a2a consumer: bind a local `127.0.0.1:PORT` an unmodified A2A client
//! points at, and forward each request over one shared QUIC connection to the
//! exposer — rewriting the Agent Card's URLs on the way back.

use std::convert::Infallible;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::stream::FuturesUnordered;
use habilis_network::iroh::endpoint::{Connection, RecvStream, SendStream};
use habilis_network::iroh::{Endpoint, EndpointAddr};
use habilis_network::net::{add_peer_addr, address_book, build_peer_endpoint};
use habilis_network::protocol::{Password, TicketAuth};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::client::conn::http1 as origin_side;
use hyper::header::{
    ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue, TRANSFER_ENCODING,
};
use hyper::server::conn::http1 as server_side;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use tokio::io::Join;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify};
use tokio::time::timeout;

use super::a2a_ticket::A2aTicket;
use super::answer_plan::{AnswerPlan, can_be_card};
use super::held_body::HeldBody;
use super::local_gate::{LocalGate, Refusal};
use super::origin_slot::{OriginSlot, Upgrade};
use super::{A2A_ALPN, A2A_TICKET_LABEL, card_rewriter, hop_headers};

/// Cap on the headers of 1 message. The default of hyper is 100, and a client that worked with the
/// origin alone must work through the bridge.
const MAX_HEADERS: usize = 1024;

/// How long the first dial keeps retrying while the exposer's address
/// propagates through the lookups.
const DISCOVERY_DEADLINE: Duration = Duration::from_secs(90);
const RETRY_DELAY: Duration = Duration::from_secs(3);

/// Cap on the local connections of 1 bridge. QUIC lets 100 of them have an open stream, and the
/// others wait in line. At the cap the new one is closed, because an old one can be in use. Each holds
/// less than 24 MiB for a client that reads nothing, so all of them hold less than 3 GiB.
pub(super) const MAX_LOCAL_CONNECTIONS: usize = 128;

/// How long a new local connection can take to send its first whole request head. Without a limit,
/// silent connections would hold each place of [`MAX_LOCAL_CONNECTIONS`]. The header timer of hyper
/// also counts the time between 2 requests, and an idle client must keep its connection.
pub(super) const FIRST_HEAD_WITHIN: Duration = Duration::from_secs(30);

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

    /// Open a bi-stream to the origin and present the ticket credential on it.
    async fn open_stream(&self) -> Result<Join<RecvStream, SendStream>> {
        let connection = self.shared.get().await?;
        let (mut send, recv) = connection.open_bi().await?;
        send.write_all(self.auth.token.as_bytes())
            .await
            .context("sending the auth token failed")?;
        Ok(tokio::io::join(recv, send))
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

/// Serve one local connection. Each request on it passes the gate and gets a bi-stream of its own on
/// the shared connection, so no request of a connection goes past the gate, and the exposer needs to
/// know no HTTP.
pub(super) async fn forward_one(bridge: &Bridge<'_>, tcp: TcpStream) -> Result<()> {
    let slot = OriginSlot::default();
    let heard = Notify::new();
    let service = service_fn(|request| {
        heard.notify_one();
        let answered = answer(bridge, &slot, request);
        async { Ok::<_, Infallible>(answered.await.unwrap_or_else(Failure::answer)) }
    });
    let mut http = server_side::Builder::new();
    http.preserve_header_case(true)
        // The answer of the origin goes back as it is, with its own date or none.
        .auto_date_header(false)
        .max_headers(MAX_HEADERS);
    let server = http.serve_connection(TokioIo::new(tcp), service);
    let server = server.with_upgrades();
    let silent = async {
        if timeout(FIRST_HEAD_WITHIN, heard.notified()).await.is_ok() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        ended = slot.run_beside(server) => ended?,
        () = silent => bail!("no whole request head came in {FIRST_HEAD_WITHIN:?}"),
    }
    if let Some(upgrade) = slot.take_upgrade() {
        slot.run_beside(upgrade.splice()).await?;
    }
    Ok(())
}

type Answer = Response<BoxBody<Bytes, hyper::Error>>;

/// Why a request got no answer of the origin.
enum Failure {
    Refused(Refusal),
    /// `CONNECT` asks the origin to be a proxy, and no A2A server is one.
    NoProxy,
    /// The exposer or the origin is not there, or it broke off before its answer was complete.
    NoAnswer(anyhow::Error),
}

impl Failure {
    fn no_answer(error: impl Into<anyhow::Error>) -> Self {
        Self::NoAnswer(error.into())
    }

    fn answer(self) -> Answer {
        let (status, reason) = match self {
            Self::Refused(refusal) => {
                tracing::debug!(reason = refusal.0, "a2a bridge refused a local client");
                (StatusCode::FORBIDDEN, refusal.0)
            }
            Self::NoProxy => (StatusCode::NOT_IMPLEMENTED, "the bridge is no proxy"),
            Self::NoAnswer(error) => {
                tracing::debug!(%error, "a2a bridge got no answer");
                (StatusCode::BAD_GATEWAY, "the origin gave no answer")
            }
        };
        let body = whole_body(format!("{{\"error\":\"{reason}\"}}"));
        let mut answer = Response::new(body);
        *answer.status_mut() = status;
        let headers = answer.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if status == StatusCode::FORBIDDEN {
            // A client that fails the gate gets no second try on this connection.
            headers.insert(CONNECTION, HeaderValue::from_static("close"));
        }
        answer
    }
}

fn whole_body(bytes: impl Into<Bytes>) -> BoxBody<Bytes, hyper::Error> {
    let body = Full::new(bytes.into());
    body.map_err(|never| match never {}).boxed()
}

async fn answer(
    bridge: &Bridge<'_>,
    slot: &OriginSlot,
    mut request: Request<Incoming>,
) -> Result<Answer, Failure> {
    let screened = bridge.gate.screen(request.headers_mut());
    screened.map_err(Failure::Refused)?;
    if request.method() == Method::CONNECT {
        return Err(Failure::NoProxy);
    }
    let client = hop_headers::asks_for_websocket(request.headers())
        .then(|| hyper::upgrade::on(&mut request));
    prepare_for_origin(&mut request, client.is_some()).map_err(Failure::no_answer)?;
    let path = request.uri().path().to_owned();

    let stream = bridge.open_stream().await.map_err(Failure::NoAnswer)?;
    let mut http = origin_side::Builder::new();
    http.preserve_header_case(true).max_headers(MAX_HEADERS);
    let connected = http.handshake(TokioIo::new(stream)).await;
    let (mut sender, connection) = connected.map_err(Failure::no_answer)?;
    slot.connect(Box::pin(connection.with_upgrades()));
    let mut answer = sender
        .send_request(request)
        .await
        .map_err(Failure::no_answer)?;

    let origin = hyper::upgrade::on(&mut answer);
    let (mut head, body) = answer.into_parts();
    hop_headers::strip(&mut head.headers);
    let content_type = head.headers.get(CONTENT_TYPE);
    let content_type = content_type.and_then(|value| value.to_str().ok());
    let to_hold = can_be_card(&path, content_type, &body.size_hint());
    match AnswerPlan::of(head.status, client.is_some(), to_hold) {
        AnswerPlan::Stream => Ok(Response::from_parts(head, body.boxed())),
        AnswerPlan::Hold => {
            let read = HeldBody::read(body).await;
            let (as_it_was, bytes) = read.map_err(Failure::no_answer)?;
            let card = bytes
                .and_then(|bytes| card_rewriter::rewrite_card_body(&bytes, &bridge.local_base));
            let Some(card) = card else {
                return Ok(Response::from_parts(head, as_it_was.boxed()));
            };
            head.headers.remove(TRANSFER_ENCODING);
            head.headers.insert(CONTENT_LENGTH, card.len().into());
            Ok(Response::from_parts(head, whole_body(card)))
        }
        AnswerPlan::Upgrade => {
            slot.upgrade(client.map(|client| Upgrade { client, origin }));
            hop_headers::mark_websocket(&mut head.headers);
            Ok(Response::from_parts(head, whole_body(Bytes::new())))
        }
        AnswerPlan::Refuse => Err(Failure::NoAnswer(anyhow!(
            "the origin changed the protocol, and the client did not ask for it"
        ))),
    }
}

/// Turn the request of the client into one of the bridge.
fn prepare_for_origin(request: &mut Request<Incoming>, websocket: bool) -> Result<()> {
    let target = request.uri().path_and_query();
    let target: Uri = target.map_or("/", |target| target.as_str()).parse()?;
    *request.uri_mut() = target;
    let headers = request.headers_mut();
    hop_headers::strip(headers);
    if websocket {
        hop_headers::mark_websocket(headers);
    }
    // Any JSON answer can hold a card, and the bridge must be able to read it.
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    Ok(())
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
