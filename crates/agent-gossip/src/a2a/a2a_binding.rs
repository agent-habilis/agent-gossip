use anyhow::{Context, Result};
use habilis_network::protocol::ct_eq;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1::Builder;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

use super::rpc_error::{A2aOp, A2aRequest, PeerRef, RpcError, parse_op};

/// Largest accepted request body. JSON-RPC calls carry one A2A Message
/// (whose wire form is itself capped by the gossip logical-body limit), so
/// this is generous headroom, not a real ceiling to engineer against.
const MAX_BODY_BYTES: usize = 256 * 1024;

/// Length of the bearer token in raw bytes (twice that in hex).
const TOKEN_BYTES: usize = 32;

/// How many HTTP requests may be queued into the event loop at once —
/// backpressure so a local client cannot flood the daemon's select loop.
pub(crate) const REQUEST_QUEUE: usize = 32;

/// The bound (but not yet served) A2A binding: created early in setup so the
/// `ready` event can carry the real port, served once the event loop starts.
pub(crate) struct A2aBinding {
    pub listener: TcpListener,
    pub port: u16,
    /// The per-daemon bearer token every JSON-RPC call must present
    /// (`Authorization: Bearer <token>`). A localhost TCP port has none of
    /// the Unix socket's filesystem permissions, so possession of the
    /// token — written to the mode-600 session state file — is the gate.
    pub token: String,
    // (The hex form is kept for the state file; the check uses the bytes below.)
    /// The same token as raw bytes, for the constant-time comparison.
    pub token_bytes: [u8; TOKEN_BYTES],
}

/// Bind 127.0.0.1:`port` (`0` = OS-assigned) and mint the bearer token.
///
/// # Errors
/// The bind itself (port in use, no permission).
pub(crate) async fn bind(port: u16) -> Result<A2aBinding> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("failed to bind the A2A endpoint on 127.0.0.1:{port}"))?;
    let bound_port = listener
        .local_addr()
        .context("bound A2A listener has no local addr")?
        .port();
    let token_bytes: [u8; TOKEN_BYTES] = rand::random();
    let token = {
        use std::fmt::Write as _;
        token_bytes.iter().fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
    };
    Ok(A2aBinding {
        listener,
        port: bound_port,
        token,
        token_bytes,
    })
}

/// Serve the binding: accept loop → per-connection HTTP/1.1 → each request
/// routed/authenticated here, then executed by the event loop via `req_tx`
/// (bounded; see [`REQUEST_QUEUE`]). Runs as a detached task for the
/// daemon's lifetime; it holds only channel ends, so daemon shutdown tears
/// it down with the runtime.
pub(crate) fn spawn(binding: A2aBinding, req_tx: mpsc::Sender<A2aRequest>) {
    let A2aBinding {
        listener,
        token_bytes,
        ..
    } = binding;
    tokio::spawn(async move {
        loop {
            let (stream, _addr) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "a2a: accept failed");
                    continue;
                }
            };
            tokio::spawn(serve_connection(stream, token_bytes, req_tx.clone()));
        }
    });
}

/// Serve one accepted connection as HTTP/1.1, dispatching every request on it
/// through [`handle`].
async fn serve_connection(
    stream: TcpStream,
    token: [u8; TOKEN_BYTES],
    req_tx: mpsc::Sender<A2aRequest>,
) {
    let io = hyper_util::rt::TokioIo::new(stream);
    let service = service_fn(move |request| {
        let req_tx = req_tx.clone();
        async move { Ok::<_, std::convert::Infallible>(handle(request, &token, &req_tx).await) }
    });
    if let Err(error) = Builder::new().serve_connection(io, service).await {
        tracing::debug!(%error, "a2a: connection ended with error");
    }
}

fn json_response(status: StatusCode, body: &serde_json::Value) -> Response<Full<Bytes>> {
    let text: String = body.to_string();
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(text)))
        .expect("static response builds")
}

fn rpc_error_response(id: &serde_json::Value, error: &RpcError) -> Response<Full<Bytes>> {
    json_response(
        StatusCode::OK,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": error.code, "message": error.message },
        }),
    )
}

/// Route one request. The URL names the target agent: `/` and `/mesh` are
/// the mesh-collective endpoint (broadcast), `/peers/<nick>` a peer.
/// Every request, of any method, must name a loopback `Host` (see
/// [`host_is_loopback`]) or it is refused with 403 before routing: a
/// DNS-rebinding name that resolves to 127.0.0.1 reaches this port carrying
/// its own foreign `Host`. (A cross-origin fetch to `127.0.0.1:<port>` sends
/// `Host: 127.0.0.1:<port>` and passes this check. A page can fetch a card,
/// which needs no token, but cannot read it: no response carries an
/// `Access-Control-Allow-Origin` header. The bearer token is what stops it
/// from calling JSON-RPC.) Cards are served unauthenticated
/// (they are public on the mesh already) but only to a loopback `Host`; every
/// JSON-RPC call also requires the bearer token.
async fn handle(
    request: Request<Incoming>,
    token: &[u8; TOKEN_BYTES],
    req_tx: &mpsc::Sender<A2aRequest>,
) -> Response<Full<Bytes>> {
    if !host_is_loopback(request.headers()) {
        return json_response(
            StatusCode::FORBIDDEN,
            &serde_json::json!({ "error": "forbidden host" }),
        );
    }
    let path = request.uri().path().to_owned();
    match (request.method(), path.as_str()) {
        (&Method::GET, "/.well-known/agent-card.json") => {
            execute(A2aOp::OwnCard, req_tx).await.map_or_else(
                |error| card_error_response(&error),
                |card| json_response(StatusCode::OK, &card),
            )
        }
        (&Method::GET, _) if is_peer_card_path(&path) => {
            let Some(peer) = peer_card_ref(&path) else {
                return not_found();
            };
            execute(A2aOp::PeerCard { peer }, req_tx).await.map_or_else(
                |error| card_error_response(&error),
                |card| json_response(StatusCode::OK, &card),
            )
        }
        (&Method::POST, _) => rpc(request, token, req_tx).await,
        _ => not_found(),
    }
}

/// True when the request carries exactly one `Host` header whose host part
/// (port stripped) is `127.0.0.1` or `localhost`, in any letter case. No
/// header, two headers, or any other name is false.
fn host_is_loopback(headers: &hyper::HeaderMap) -> bool {
    let mut values = headers.get_all(hyper::header::HOST).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Ok(text) = value.to_str() else {
        return false;
    };
    let (name, port) = text.split_once(':').unwrap_or((text, ""));
    port.bytes().all(|byte| byte.is_ascii_digit())
        && (name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost"))
}

/// Decode the 64 lowercase hex digits of a bearer token; anything else is `None`.
fn decode_token(hex: &str) -> Option<[u8; TOKEN_BYTES]> {
    // Lowercase hex only, the one form the daemon mints: `from_str_radix` alone
    // would also take uppercase digits and a leading `+`.
    let lowercase_hex = hex
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if hex.len() != TOKEN_BYTES * 2 || !lowercase_hex {
        return None;
    }
    let mut out = [0u8; TOKEN_BYTES];
    let (pairs, _): (&[[u8; 2]], &[u8]) = hex.as_bytes().as_chunks();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let pair = std::str::from_utf8(pair.as_slice()).ok()?;
        *slot = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

fn not_found() -> Response<Full<Bytes>> {
    json_response(
        StatusCode::NOT_FOUND,
        &serde_json::json!({ "error": "not found" }),
    )
}

fn card_error_response(error: &RpcError) -> Response<Full<Bytes>> {
    json_response(
        StatusCode::NOT_FOUND,
        &serde_json::json!({ "error": error.message }),
    )
}

fn is_peer_card_path(path: &str) -> bool {
    path.starts_with("/peers/") && path.ends_with("/.well-known/agent-card.json")
}

fn peer_card_ref(path: &str) -> Option<PeerRef> {
    let text = path
        .strip_prefix("/peers/")?
        .strip_suffix("/.well-known/agent-card.json")?;
    PeerRef::parse(text)
}

/// The JSON-RPC POST path: authenticate, parse, resolve the URL target,
/// execute in the loop, wrap the result.
async fn rpc(
    request: Request<Incoming>,
    token: &[u8; TOKEN_BYTES],
    req_tx: &mpsc::Sender<A2aRequest>,
) -> Response<Full<Bytes>> {
    let header = request.headers().get("authorization");
    let text: Option<&str> = header.and_then(|value| value.to_str().ok());
    let presented = text
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(decode_token);
    let authorized: bool = presented.is_some_and(|bytes| ct_eq(token, &bytes));
    if !authorized {
        return json_response(
            StatusCode::UNAUTHORIZED,
            &serde_json::json!({ "error": "missing or invalid bearer token" }),
        );
    }
    let target = match request.uri().path() {
        "/" | "/mesh" => None,
        path => match path.strip_prefix("/peers/").and_then(PeerRef::parse) {
            Some(peer) => Some(peer),
            None => return not_found(),
        },
    };
    let body = match read_body(request).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let envelope: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json_response(
                StatusCode::OK,
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("parse error: {error}") },
                }),
            );
        }
    };
    let id = envelope["id"].clone();
    let Some(method) = envelope["method"].as_str() else {
        return rpc_error_response(&id, &RpcError::invalid_params("method is required"));
    };
    let op = match parse_op(method, &envelope["params"], target) {
        Ok(op) => op,
        Err(error) => return rpc_error_response(&id, &error),
    };
    match execute(op, req_tx).await {
        Ok(result) => json_response(
            StatusCode::OK,
            &serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        ),
        Err(error) => rpc_error_response(&id, &error),
    }
}

async fn read_body(request: Request<Incoming>) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    let limited = http_body_util::Limited::new(request.into_body(), MAX_BODY_BYTES);
    match limited.collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(_) => Err(Box::new(json_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            &serde_json::json!({ "error": "request body too large" }),
        ))),
    }
}

/// Hand one op to the event loop and await its outcome.
async fn execute(
    op: A2aOp,
    req_tx: &mpsc::Sender<A2aRequest>,
) -> Result<serde_json::Value, RpcError> {
    let (resp_tx, resp_rx) = oneshot::channel();
    let request = A2aRequest {
        op,
        response: resp_tx,
    };
    if req_tx.send(request).await.is_err() {
        return Err(RpcError::internal("daemon event loop is gone"));
    }
    resp_rx
        .await
        .unwrap_or_else(|_| Err(RpcError::internal("daemon dropped the request")))
}

#[cfg(test)]
mod peer_card_error_tests {
    use habilis_network::embed::KeyOfError;
    use habilis_network::protocol::Nickname;
    use http_body_util::BodyExt as _;
    use hyper::StatusCode;

    use crate::a2a::rpc_error;

    /// The roster of a host holds two live keys of one nickname only for a moment: the gate admits
    /// one key, and a refused one ages out. While the two are live, the route does not pick one of
    /// them, and its answer names the nickname.
    #[tokio::test]
    async fn a_nickname_of_two_live_keys_gets_a_404_that_names_the_nickname_and_the_two_members() {
        let nickname = Nickname::from("dup");

        let error = rpc_error::address_error(&nickname, KeyOfError::Ambiguous);
        let response = super::card_error_response(&error);

        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "a nickname of two live keys is served"
        );
        let body = response
            .into_body()
            .collect()
            .await
            .expect("a response built from one buffer has no read error")
            .to_bytes();
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains("two or more"),
            "the error does not say that the nickname names two members: {text}"
        );
        assert!(
            text.contains("'dup'"),
            "the error does not name the nickname that is refused: {text}"
        );
    }
}
