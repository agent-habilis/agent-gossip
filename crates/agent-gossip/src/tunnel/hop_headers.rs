use hyper::HeaderMap;
use hyper::header::{
    CONNECTION, CONTENT_LENGTH, HOST, HeaderName, HeaderValue, TRANSFER_ENCODING, UPGRADE,
};

/// The names that belong to 1 connection and not to the message (RFC 9110, 7.6.1). `Transfer-Encoding`
/// stays: hyper writes the body as it says.
const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "http2-settings",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "upgrade",
];

/// Remove what belongs to 1 connection, and each name that `Connection` lists.
pub(super) fn strip(headers: &mut HeaderMap) {
    let connection = headers.get_all(CONNECTION).iter();
    let lists = connection.filter_map(|value| value.to_str().ok());
    let names = lists.flat_map(|list| list.split(','));
    let parsed = names.filter_map(|name| name.trim().parse().ok());
    let listed: Vec<HeaderName> = parsed.collect();
    for name in listed {
        // Without one of these it would be another message.
        if ![CONTENT_LENGTH, HOST, TRANSFER_ENCODING].contains(&name) {
            headers.remove(name);
        }
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
}

/// Whether the client asks for a WebSocket. It is the only upgrade that passes: after any other one
/// the client sends more requests, each with the token of the bridge, in bytes that the bridge does
/// not read.
pub(super) fn asks_for_websocket(headers: &HeaderMap) -> bool {
    let offers = headers.get_all(UPGRADE).iter();
    let mut lists = offers.filter_map(|value| value.to_str().ok());
    let is_websocket = |name: &str| name.trim().eq_ignore_ascii_case("websocket");
    lists.any(|list| list.split(',').any(is_websocket))
}

pub(super) fn mark_websocket(headers: &mut HeaderMap) {
    headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
}
