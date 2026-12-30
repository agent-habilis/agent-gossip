//! Rewrite the A2A Agent Card's absolute endpoint URLs to the local bridge
//! address as the response streams back to the client.
//!
//! Why this exists: an Agent Card's `url` is absolute. A raw tunnel would hand
//! a remote client `http://origin-host:9999/…`, which the client then tries to
//! reach on *its own* network — defeating the bridge. Rewriting `url` (and
//! `additionalInterfaces[].url`) to `http://127.0.0.1:LOCAL`, path preserved,
//! makes the client POST back through the bridge.
//!
//! Detection is by content, not by pairing requests to responses: only a
//! bounded `application/json` response is buffered and parsed; if it looks like
//! a card (a well-known card, or a JSON-RPC envelope whose `result` is one) its
//! URLs are rewritten, otherwise it is emitted untouched. Every other response
//! — `text/event-stream` (SSE), chunked, close-delimited, oversized — streams
//! through byte-for-byte, so `message/stream` and `tasks/*` are never buffered.

use serde_json::Value;

/// Cap on a buffered card response. A real Agent Card is a few KB; anything
/// larger is not a card and is streamed through unbuffered rather than held.
const MAX_CARD_BYTES: usize = 1024 * 1024;

/// Cap on the header block before we give up framing this connection and fall
/// back to raw passthrough — real HTTP headers are far smaller.
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// Where the downstream scanner is within the current response.
enum State {
    /// Accumulating the status line + header block until the blank line.
    Head,
    /// A card candidate (`application/json`, `Content-Length` ≤ cap): collect
    /// the whole body, then rewrite and emit with a corrected length.
    BufferBody(Buffered),
    /// A framed, non-card body: pass exactly `remaining` bytes through, then
    /// look for the next response.
    StreamBody { remaining: usize },
    /// Latched once we hit a response we cannot cleanly frame (chunked,
    /// close-delimited, over-long header): everything after streams verbatim.
    /// Safe because the card is fetched first, on its own framed response.
    Raw,
}

/// A card candidate being collected: its header, the body so far, and how many
/// body bytes are still to come.
struct Buffered {
    header: Vec<u8>,
    body: Vec<u8>,
    remaining: usize,
}

/// A streaming rewriter for one bi-stream's response direction. Fed response
/// bytes with [`Self::feed`]; returns the bytes to forward to the client.
pub(super) struct CardRewriter {
    /// The local bridge base to rewrite card URLs onto, e.g.
    /// `http://127.0.0.1:8080` — no trailing slash, no path.
    local_base: String,
    state: State,
    pending: Vec<u8>,
}

impl CardRewriter {
    pub(super) fn new(local_base: String) -> Self {
        Self {
            local_base,
            state: State::Head,
            pending: Vec::new(),
        }
    }

    /// Feed a chunk of response bytes; returns the (possibly rewritten) bytes to
    /// write to the client.
    pub(super) fn feed(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        self.process(&mut out);
        out
    }

    /// Flush any bytes still buffered when the response stream ends (a card
    /// whose body never completed is emitted verbatim rather than dropped).
    pub(super) fn finish(&mut self) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.pending);
        if let State::BufferBody(buffered) = std::mem::replace(&mut self.state, State::Head) {
            let mut flushed = buffered.header;
            flushed.extend_from_slice(&buffered.body);
            flushed.extend_from_slice(&out);
            out = flushed;
        }
        out
    }

    /// Each arm takes the state by value and returns the next one, so it owns
    /// the data it needs and can call `&mut self` helpers freely.
    fn process(&mut self, out: &mut Vec<u8>) {
        loop {
            let (next, keep_going) = match std::mem::replace(&mut self.state, State::Head) {
                State::Raw => {
                    out.append(&mut self.pending);
                    (State::Raw, false)
                }
                State::Head => self.advance_head(out),
                State::StreamBody { remaining } => self.advance_stream_body(remaining, out),
                State::BufferBody(buffered) => self.advance_buffer_body(buffered, out),
            };
            self.state = next;
            if !keep_going {
                return;
            }
        }
    }

    /// Wait for the header block, then dispatch on its content. `false` means
    /// more bytes are needed before progress can continue.
    fn advance_head(&mut self, out: &mut Vec<u8>) -> (State, bool) {
        let Some(blank_line) = find_head_end(&self.pending) else {
            let next = if self.pending.len() > MAX_HEAD_BYTES {
                State::Raw
            } else {
                State::Head
            };
            return (next, false);
        };
        let header: Vec<u8> = self.pending.drain(..blank_line + 4).collect();
        (Self::dispatch_header(header, out), true)
    }

    /// Pass framed bytes straight through until `remaining` is exhausted.
    fn advance_stream_body(&mut self, mut remaining: usize, out: &mut Vec<u8>) -> (State, bool) {
        let take = remaining.min(self.pending.len());
        out.extend(self.pending.drain(..take));
        remaining -= take;
        if remaining > 0 {
            return (State::StreamBody { remaining }, false);
        }
        (State::Head, true)
    }

    /// Accumulate framed bytes into the buffered body until `remaining` is
    /// exhausted, then emit the (possibly rewritten) card.
    fn advance_buffer_body(&mut self, mut buffered: Buffered, out: &mut Vec<u8>) -> (State, bool) {
        let take = buffered.remaining.min(self.pending.len());
        buffered.body.extend(self.pending.drain(..take));
        buffered.remaining -= take;
        if buffered.remaining > 0 {
            return (State::BufferBody(buffered), false);
        }
        self.emit_buffered(&buffered.header, &buffered.body, out);
        (State::Head, true)
    }

    /// Classify a just-completed header block and pick the next state.
    fn dispatch_header(header: Vec<u8>, out: &mut Vec<u8>) -> State {
        let info = HeaderInfo::parse(&header);
        if info.chunked || (info.content_length.is_none() && info.has_body()) {
            // Un-frameable for keep-alive purposes: emit the header and stream
            // the rest of the connection verbatim.
            out.extend_from_slice(&header);
            return State::Raw;
        }
        let Some(len) = info.content_length else {
            // No body (204/304/1xx, or Content-Length: 0 implied) — header only.
            out.extend_from_slice(&header);
            return State::Head;
        };
        if info.json && len <= MAX_CARD_BYTES {
            State::BufferBody(Buffered {
                header,
                body: Vec::with_capacity(len),
                remaining: len,
            })
        } else {
            out.extend_from_slice(&header);
            State::StreamBody { remaining: len }
        }
    }

    /// A buffered card candidate is complete: rewrite if it is a card, else
    /// emit it verbatim.
    fn emit_buffered(&self, header: &[u8], body: &[u8], out: &mut Vec<u8>) {
        if let Some(rewritten) = rewrite_card_body(body, &self.local_base) {
            out.extend_from_slice(&rewrite_content_length(header, rewritten.len()));
            out.extend_from_slice(&rewritten);
        } else {
            out.extend_from_slice(header);
            out.extend_from_slice(body);
        }
    }
}

/// Index of the blank line that ends the head (the offset of its `\r\n\r\n`).
pub(super) fn find_head_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

/// The header facts the framer needs.
struct HeaderInfo {
    content_length: Option<usize>,
    chunked: bool,
    json: bool,
    status: u16,
}

impl HeaderInfo {
    fn parse(header: &[u8]) -> Self {
        let text = String::from_utf8_lossy(header);
        let mut lines = text.split("\r\n");
        let status = lines.next().and_then(parse_status_code).unwrap_or_default();
        let mut content_length = None;
        let mut chunked = false;
        let mut json = false;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().ok();
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.to_ascii_lowercase().contains("chunked");
            } else if name.eq_ignore_ascii_case("content-type") {
                json = value.to_ascii_lowercase().contains("application/json");
            }
        }
        Self {
            content_length,
            chunked,
            json,
            status,
        }
    }

    /// Whether a response with this status line is allowed to carry a body at
    /// all (1xx / 204 / 304 never do, per HTTP/1.1).
    fn has_body(&self) -> bool {
        !(self.status == 204 || self.status == 304 || (100..200).contains(&self.status))
    }
}

fn parse_status_code(line: &str) -> Option<u16> {
    let mut parts = line.split_ascii_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

/// Rebuild `header` with its `Content-Length` set to `len` (a card's body
/// grows or shrinks when its URLs are rewritten). A header block always has a
/// `Content-Length` here — this branch only runs for a buffered, length-framed
/// response — so the value is replaced in place.
fn rewrite_content_length(header: &[u8], len: usize) -> Vec<u8> {
    let text = String::from_utf8_lossy(header);
    let mut rebuilt = String::with_capacity(text.len());
    for (index, line) in text.split("\r\n").enumerate() {
        if index > 0 {
            rebuilt.push_str("\r\n");
        }
        if line
            .split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        {
            rebuilt.push_str("Content-Length: ");
            rebuilt.push_str(&len.to_string());
        } else {
            rebuilt.push_str(line);
        }
    }
    rebuilt.into_bytes()
}

/// Parse `body` as JSON and, if it is an Agent Card (or a JSON-RPC envelope
/// wrapping one), rewrite its endpoint URLs onto `local_base`. Returns the
/// re-serialized body only when something changed; `None` leaves the original
/// bytes untouched (not JSON, not a card, or nothing to rewrite).
fn rewrite_card_body(body: &[u8], local_base: &str) -> Option<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(body).ok()?;
    if rewrite_value(&mut value, local_base) {
        serde_json::to_vec(&value).ok()
    } else {
        None
    }
}

fn rewrite_value(value: &mut Value, local_base: &str) -> bool {
    let Some(map) = value.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    // JSON-RPC envelope: the authenticated extended card rides in `result`.
    if let Some(result) = map.get_mut("result") {
        changed |= rewrite_value(result, local_base);
    }
    if is_card(map) {
        changed |= rewrite_card_object(map, local_base);
    }
    changed
}

/// A card is a JSON object with a string `url` plus at least one field only an
/// Agent Card carries — so an unrelated object that merely has a `url` is left
/// alone.
fn is_card(map: &serde_json::Map<String, Value>) -> bool {
    let has_url: bool = map.get("url").is_some_and(Value::is_string);
    has_url
        && (map.contains_key("skills")
            || map.contains_key("capabilities")
            || map.contains_key("protocolVersion"))
}

fn rewrite_card_object(map: &mut serde_json::Map<String, Value>, local_base: &str) -> bool {
    let mut changed = rewrite_url_field(map, local_base);
    if let Some(Value::Array(interfaces)) = map.get_mut("additionalInterfaces") {
        for entry in interfaces.iter_mut().filter_map(Value::as_object_mut) {
            changed |= rewrite_url_field(entry, local_base);
        }
    }
    changed
}

fn rewrite_url_field(map: &mut serde_json::Map<String, Value>, local_base: &str) -> bool {
    let Some(Value::String(url)) = map.get("url") else {
        return false;
    };
    let Some(rewritten) = rewrite_url(url, local_base) else {
        return false;
    };
    map.insert("url".to_owned(), Value::String(rewritten));
    true
}

/// Swap an absolute `http(s)://authority` for `local_base`, preserving the
/// path + query. A non-http(s) URL (a gRPC target, say) is left as-is (`None`).
fn rewrite_url(url: &str, local_base: &str) -> Option<String> {
    let after_scheme = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let rest_start = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let rest = &after_scheme[rest_start..];
    Some(format!("{local_base}{rest}"))
}

#[cfg(test)]
mod tests {
    const LOCAL_BASE: &str = "http://127.0.0.1:8080";
    const LOCAL_RPC: &str = "http://127.0.0.1:8080/rpc";
    const LOCAL_A2A: &str = "http://127.0.0.1:8080/a2a";
    const LOCAL_PATH: &str = "http://127.0.0.1:8080/path?q=1";
    const GRPC_ORIGIN: &str = "grpc://origin:9999";
    const HTTP_ORIGIN: &str = "http://origin:9999";
    const HTTPS_PATH_ORIGIN: &str = "https://origin:9999/path?q=1";

    use super::{CardRewriter, rewrite_url};
    use crate::tunnel::tests as fixtures;

    /// Drive the whole `body` through in one feed plus a finish, returning the
    /// forwarded bytes.
    fn run(response: &[u8]) -> Vec<u8> {
        let mut rewriter = CardRewriter::new(LOCAL_BASE.to_owned());
        let mut out = rewriter.feed(response);
        out.extend(rewriter.finish());
        out
    }

    /// Same, but fed one byte at a time — the framing must not depend on how
    /// the stream is chunked.
    fn run_bytewise(response: &[u8]) -> Vec<u8> {
        let mut rewriter = CardRewriter::new(LOCAL_BASE.to_owned());
        let mut out = Vec::new();
        for byte in response {
            out.extend(rewriter.feed(&[*byte]));
        }
        out.extend(rewriter.finish());
        out
    }

    fn body_of(response: &[u8]) -> String {
        let text = String::from_utf8_lossy(response);
        let (_, body) = text.split_once("\r\n\r\n").expect("has a body");
        body.to_owned()
    }

    #[test]
    fn rewrites_the_card_url_preserving_path() {
        let out = run(&fixtures::card_response("http://origin.internal:9999/a2a"));
        let body = body_of(&out);
        assert!(
            body.contains(&format!(
                "{q}url{q}:{q}http://127.0.0.1:8080/a2a{q}",
                q = '"'
            )),
            "url rewritten to the local base, path preserved: {body}"
        );
    }

    #[test]
    fn corrects_the_content_length_after_rewrite() {
        let out = run(&fixtures::card_response(
            "http://a-very-long-origin-hostname.example:9999/a2a",
        ));
        let text = String::from_utf8_lossy(&out);
        let header: Option<&str> = text
            .split("\r\n")
            .find_map(|line| line.strip_prefix("Content-Length: "));
        let declared: usize = header
            .and_then(|value| value.parse().ok())
            .expect("the rewritten response is framed by length, so the header is always emitted");
        assert_eq!(
            declared,
            body_of(&out).len(),
            "length matches the rewritten body"
        );
    }

    #[test]
    fn rewrites_the_url_when_streamed_one_byte_at_a_time() {
        let out = run_bytewise(&fixtures::card_response("http://origin.internal:9999/rpc"));
        assert!(
            body_of(&out).contains(LOCAL_RPC),
            "the rpc url is rewritten to the local base"
        );
    }

    #[test]
    fn passes_a_non_card_json_response_through_unchanged() {
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"taskId": "abc", "status": "working"}}).to_string();
        let response = fixtures::json_response(&body);
        assert_eq!(run(&response), response, "non-card JSON is byte-identical");
    }

    #[test]
    fn rewrites_the_extended_card_inside_a_json_rpc_envelope() {
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "0.3.0", "name": "x", "url": "http://origin:9999/rpc", "capabilities": {}}}).to_string();
        let response = fixtures::json_response(&body);
        let out = run(&response);
        assert!(
            body_of(&out).contains(LOCAL_RPC),
            "the rpc url is rewritten to the local base"
        );
    }

    #[test]
    fn streams_an_event_stream_through_untouched() {
        // SSE: text/event-stream, never buffered even though it has a card-ish
        // path — its Content-Type gates it out of the JSON-buffer branch.
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 20\r\n\r\ndata: hello\r\n\r\nxxx";
        assert_eq!(run(response), response, "SSE bytes forwarded verbatim");
    }

    #[test]
    fn streams_a_chunked_response_through_untouched() {
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(run(response), response, "chunked bytes forwarded verbatim");
    }

    #[test]
    fn pairs_two_keep_alive_responses() {
        // A card, then a plain 204 — the second must not be swallowed by the
        // first's body framing.
        let mut first = fixtures::card_response("http://origin:9999/a2a");
        first.extend_from_slice(b"HTTP/1.1 204 No Content\r\n\r\n");
        let out = run(&first);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains(LOCAL_A2A), "card rewritten");
        assert!(text.contains("204 No Content"), "trailing 204 survives");
    }

    #[test]
    fn flushes_an_unfinished_card_verbatim_on_finish() {
        let response = fixtures::card_response("http://origin:9999/a2a");
        let truncated = &response[..response.len() - 5];
        assert_eq!(run(truncated), truncated, "partial card is not dropped");
    }

    #[test]
    fn streams_everything_after_a_chunked_response_verbatim() {
        let mut response =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_vec();
        response.extend(fixtures::card_response("http://origin:9999/a2a"));
        assert_eq!(run(&response), response, "the raw latch never releases");
    }

    #[test]
    fn streams_an_overlong_header_block_verbatim() {
        let mut response = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
        response.extend(vec![b'a'; super::MAX_HEAD_BYTES + 1]);
        response.extend(b"\r\n\r\n");
        response.extend(fixtures::card_response("http://origin:9999/a2a"));
        let mut rewriter = CardRewriter::new(LOCAL_BASE.to_owned());
        let mut out = rewriter.feed(&response[..super::MAX_HEAD_BYTES + 100]);
        out.extend(rewriter.feed(&response[super::MAX_HEAD_BYTES + 100..]));
        out.extend(rewriter.finish());
        assert_eq!(out, response, "unframeable header latches raw");
    }

    #[test]
    fn rewrite_url_leaves_non_http_targets_alone() {
        assert_eq!(
            rewrite_url(GRPC_ORIGIN, LOCAL_BASE),
            None,
            "a non-http origin is not rewritten"
        );
        assert_eq!(
            rewrite_url(HTTP_ORIGIN, LOCAL_BASE).as_deref(),
            Some(LOCAL_BASE),
            "an http origin is rewritten to the local base"
        );
        assert_eq!(
            rewrite_url(HTTPS_PATH_ORIGIN, LOCAL_BASE).as_deref(),
            Some(LOCAL_PATH),
            "the query and path survive the rewrite"
        );
    }
}

#[cfg(test)]
mod properties {
    use arbitrary::{Result, Unstructured};
    use habilis_network_property::Property;

    use super::CardRewriter;
    use crate::property_input;
    use crate::tunnel::card_rewriter;

    const LOCAL_BASE: &str = "http://127.0.0.1:8080";

    /// A response, and whether its head is the one of a card with its length stated.
    fn response(input: &mut Unstructured<'_>) -> Result<(Vec<u8>, bool)> {
        let url = format!(
            "https://origin:9999/{}",
            habilis_network_property::unicode_text(input, 0..=8)?
        );
        let card = serde_json::json!({"url": url, "skills": []}).to_string();
        let body = property_input::near(input, &card)?;
        let json: bool = input.arbitrary()?;
        let kind = if json {
            "application/json"
        } else {
            "text/event-stream"
        };
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        Ok((format!("{head}{body}").into_bytes(), json))
    }

    fn forwarded<'part>(parts: impl IntoIterator<Item = &'part [u8]>) -> Vec<u8> {
        let mut rewriter = CardRewriter::new(LOCAL_BASE.to_owned());
        let mut out = Vec::new();
        for part in parts {
            out.extend(rewriter.feed(part));
        }
        out.extend(rewriter.finish());
        out
    }

    #[test]
    fn prop_the_rewrite_does_not_depend_on_the_parts_and_keeps_the_length_true() {
        let mut rewritten = 0_u32;
        Property::new(4096).check(|input| {
            let (response, json) = response(input)?;
            let cuts: Vec<usize> = habilis_network_property::collection(input, 0..=6, |input| {
                input.int_in_range(0..=response.len())
            })?;
            let mut cuts: Vec<usize> = cuts.into_iter().chain([0, response.len()]).collect();
            cuts.sort_unstable();

            let whole = forwarded([response.as_slice()]);
            let parts = cuts.windows(2).map(|pair| &response[pair[0]..pair[1]]);
            assert_eq!(
                forwarded(parts),
                whole,
                "the parts changed the bytes: {cuts:?}"
            );

            if !json {
                assert_eq!(whole, response, "a response that is no card changed");
                return Ok(());
            }
            let end =
                card_rewriter::find_head_end(&whole).expect("the rewrite keeps the blank line") + 4;
            let head = String::from_utf8_lossy(&whole[..end]).into_owned();
            let stated = format!("Content-Length: {}\r\n", whole.len() - end);
            rewritten += u32::from(whole != response);
            assert!(
                head.contains(&stated),
                "a client would wait for more, or cut the body: {head:?}"
            );
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(
            rewritten >= floor,
            "too few cards were rewritten: {rewritten}"
        );
    }

    fn byte(input: &mut Unstructured<'_>) -> Result<u8> {
        input.arbitrary()
    }

    #[test]
    fn prop_no_bytes_panic_the_rewriter() {
        Property::new(4096).check(|input| {
            let noise: Vec<u8> = habilis_network_property::collection(input, 0..=256, byte)?;
            let _ = forwarded([noise.as_slice()]);
            let (response, _) = response(input)?;
            let mut damaged = response;
            let place = input.int_in_range(0..=damaged.len() - 1)?;
            damaged[place] = input.arbitrary()?;
            let _ = forwarded([damaged.as_slice()]);
            Ok(())
        });
    }
}
