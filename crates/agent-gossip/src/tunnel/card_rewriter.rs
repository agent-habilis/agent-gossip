//! Rewrite the A2A Agent Card's absolute endpoint URLs to the local bridge
//! address on the way back to the client.
//!
//! Why this exists: each `url` of an Agent Card is absolute. A raw tunnel would
//! hand a remote client `http://origin-host:9999/…`, which the client then tries
//! to reach on *its own* network — defeating the bridge. Rewriting each one to
//! `http://127.0.0.1:LOCAL`, path preserved, makes the client POST back through
//! the bridge. A card of A2A 1.0 has them in `supportedInterfaces`. A card of
//! 0.3 has its own `url`, and more of them in `additionalInterfaces`.
//!
//! The content alone decides what is rewritten: a card is also the `result` of
//! a JSON-RPC envelope. The path counts only before that, for a body with no
//! length: the bridge holds one, and so can rewrite it, only at a path of a
//! card (`can_be_card` in `answer_plan.rs`).

use serde_json::Value;

/// Parse `body` as JSON and, if it is an Agent Card (or a JSON-RPC envelope
/// wrapping one), rewrite its endpoint URLs onto `local_base`. Returns the
/// re-serialized body only when something changed; `None` leaves the original
/// bytes untouched (not JSON, not a card, or nothing to rewrite).
pub(super) fn rewrite_card_body(body: &[u8], local_base: &str) -> Option<Vec<u8>> {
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

/// A card is a JSON object with an address plus at least one field only an
/// Agent Card carries — so an unrelated object that merely has a `url` is left
/// alone.
fn is_card(map: &serde_json::Map<String, Value>) -> bool {
    let has_address: bool = map.get("url").is_some_and(Value::is_string)
        || map.get("supportedInterfaces").is_some_and(Value::is_array);
    has_address
        && (map.contains_key("skills")
            || map.contains_key("capabilities")
            || map.contains_key("protocolVersion"))
}

fn rewrite_card_object(map: &mut serde_json::Map<String, Value>, local_base: &str) -> bool {
    let mut changed = rewrite_url_field(map, local_base);
    for list in ["supportedInterfaces", "additionalInterfaces"] {
        let interfaces = map.get_mut(list).and_then(Value::as_array_mut);
        for entry in interfaces
            .into_iter()
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            changed |= rewrite_url_field(entry, local_base);
        }
    }
    changed
}

/// Whether the `url` of `map`, a card or 1 of its interfaces, is for gRPC. The bridge speaks HTTP/1.
fn speaks_grpc(map: &serde_json::Map<String, Value>) -> bool {
    let protocols =
        ["protocolBinding", "transport", "preferredTransport"].map(|field| map.get(field));
    let mut known = protocols.into_iter().flatten().filter_map(Value::as_str);
    known.any(|name| name.eq_ignore_ascii_case("GRPC"))
}

fn rewrite_url_field(map: &mut serde_json::Map<String, Value>, local_base: &str) -> bool {
    if speaks_grpc(map) {
        return false;
    }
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

    use crate::tunnel::tests as fixtures;

    /// What a client gets through the real bridge when the origin answers with `response`.
    async fn run(response: &[u8]) -> Vec<u8> {
        run_each(&[response]).await
    }

    /// The same for 1 request after the other on 1 local connection.
    async fn run_each(responses: &[&[u8]]) -> Vec<u8> {
        fixtures::through_the_bridge(LOCAL_BASE, responses, usize::MAX).await
    }

    /// Same as `run`, but the origin writes one byte at a time — the framing must not depend on how
    /// the stream is chunked.
    async fn run_bytewise(response: &[u8]) -> Vec<u8> {
        fixtures::through_the_bridge(LOCAL_BASE, &[response], 1).await
    }

    fn body_of(response: &[u8]) -> String {
        let text = String::from_utf8_lossy(response);
        let (_, body) = text.split_once("\r\n\r\n").expect("has a body");
        body.to_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rewrites_the_card_url_preserving_path() {
        let out = run(&fixtures::card_response("http://origin.internal:9999/a2a")).await;
        let body = body_of(&out);
        assert!(
            body.contains(&format!(
                "{q}url{q}:{q}http://127.0.0.1:8080/a2a{q}",
                q = '"'
            )),
            "url rewritten to the local base, path preserved: {body}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn corrects_the_content_length_after_rewrite() {
        let out = run(&fixtures::card_response(
            "http://a-very-long-origin-hostname.example:9999/a2a",
        ))
        .await;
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rewrites_the_url_when_streamed_one_byte_at_a_time() {
        let out = run_bytewise(&fixtures::card_response("http://origin.internal:9999/rpc")).await;
        assert!(
            body_of(&out).contains(LOCAL_RPC),
            "the rpc url is rewritten to the local base"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn passes_a_non_card_json_response_through_unchanged() {
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"taskId": "abc", "status": "working"}}).to_string();
        let response = fixtures::json_response(&body);
        assert_eq!(
            run(&response).await,
            response,
            "non-card JSON is byte-identical"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rewrites_the_extended_card_inside_a_json_rpc_envelope() {
        let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "0.3.0", "name": "x", "url": "http://origin:9999/rpc", "capabilities": {}}}).to_string();
        let response = fixtures::json_response(&body);
        let out = run(&response).await;
        assert!(
            body_of(&out).contains(LOCAL_RPC),
            "the rpc url is rewritten to the local base"
        );
    }

    /// A card of A2A 1.0 has no `url` of its own: each interface has one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rewrites_each_interface_of_a_card_with_no_url_of_its_own() {
        let card = serde_json::json!({
            "name": "x",
            "capabilities": {},
            "supportedInterfaces": [
                {"url": "http://origin:9999/rpc", "protocolBinding": "JSONRPC"},
                {"url": GRPC_ORIGIN, "protocolBinding": "GRPC"},
                {"url": "http://origin:9999/a2a", "protocolBinding": "HTTP+JSON"},
            ],
        });
        let envelope = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": &card});
        for (body, at) in [
            (&card, "/supportedInterfaces"),
            (&envelope, "/result/supportedInterfaces"),
        ] {
            let out = run(&fixtures::json_response(&body.to_string())).await;
            let shown: serde_json::Value =
                serde_json::from_str(&body_of(&out)).expect("a card stays JSON");
            let interfaces = shown.pointer(at).and_then(serde_json::Value::as_array);
            let urls: Vec<_> = interfaces
                .expect("the list of the card stays")
                .iter()
                .map(|entry| &entry["url"])
                .collect();
            assert_eq!(
                urls,
                [LOCAL_RPC, GRPC_ORIGIN, LOCAL_A2A],
                "a client would go past the bridge: {at}"
            );
        }
    }

    /// The bridge speaks HTTP/1, so an address for gRPC is of no use on it. Each other address of the
    /// card changes.
    #[test]
    fn leaves_each_address_for_grpc() {
        let origin = "https://origin:9999/a2a";
        for grpc in ["GRPC", "grpc"] {
            for (card, expected) in [
                (
                    serde_json::json!({"skills": [], "supportedInterfaces": [
                        {"url": origin, "protocolBinding": grpc},
                        {"url": origin, "protocolBinding": "JSONRPC"},
                    ]}),
                    serde_json::json!({"skills": [], "supportedInterfaces": [
                        {"url": origin, "protocolBinding": grpc},
                        {"url": LOCAL_A2A, "protocolBinding": "JSONRPC"},
                    ]}),
                ),
                (
                    serde_json::json!({"skills": [], "url": origin, "preferredTransport": grpc,
                        "additionalInterfaces": [{"url": origin, "transport": "JSONRPC"}]}),
                    serde_json::json!({"skills": [], "url": origin, "preferredTransport": grpc,
                        "additionalInterfaces": [{"url": LOCAL_A2A, "transport": "JSONRPC"}]}),
                ),
                (
                    serde_json::json!({"skills": [], "url": origin, "preferredTransport": "JSONRPC",
                        "additionalInterfaces": [{"url": origin, "transport": grpc}]}),
                    serde_json::json!({"skills": [], "url": LOCAL_A2A, "preferredTransport": "JSONRPC",
                        "additionalInterfaces": [{"url": origin, "transport": grpc}]}),
                ),
            ] {
                let body = super::rewrite_card_body(card.to_string().as_bytes(), LOCAL_BASE)
                    .expect("1 address of the card is for the bridge");
                let shown: serde_json::Value =
                    serde_json::from_slice(&body).expect("a card stays JSON");
                assert_eq!(shown, expected, "a client would speak gRPC to the bridge");
            }
        }
    }

    /// Only the card that is the answer changes. A list of the same name, or a card inside a task, is
    /// content of the agent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn leaves_the_interfaces_of_an_answer_that_is_no_card() {
        let interfaces = serde_json::json!([{"url": "http://origin:9999/rpc"}]);
        let quoted = serde_json::json!({"skills": [], "supportedInterfaces": &interfaces});
        for body in [
            serde_json::json!({"id": "t", "supportedInterfaces": &interfaces}),
            serde_json::json!({"result": {"id": "t", "supportedInterfaces": &interfaces}}),
            serde_json::json!({"result": {"artifacts": [{"parts": [{"data": quoted}]}]}}),
        ] {
            let response = fixtures::json_response(&body.to_string());
            assert_eq!(
                run(&response).await,
                response,
                "the bridge changed what the agent said: {body}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn streams_an_event_stream_through_untouched() {
        // SSE: text/event-stream, never buffered even though it has a card-ish
        // path — its Content-Type gates it out of the JSON-buffer branch.
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 20\r\n\r\ndata: hello\r\n\r\nxxx";
        assert_eq!(
            run(response).await,
            response,
            "SSE bytes forwarded verbatim"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn streams_a_chunked_response_through_untouched() {
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        assert_eq!(
            run(response).await,
            response,
            "chunked bytes forwarded verbatim"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pairs_two_keep_alive_responses() {
        // A card, then a plain 204 — the second must not be swallowed by the
        // first's body framing.
        let first = fixtures::card_response("http://origin:9999/a2a");
        let out = run_each(&[&first, b"HTTP/1.1 204 No Content\r\n\r\n"]).await;
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains(LOCAL_A2A), "card rewritten");
        assert!(text.contains("204 No Content"), "trailing 204 survives");
    }

    /// A part of a card is of no use, and the client must know that the origin broke off.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_card_that_breaks_off_is_an_error() {
        let response = fixtures::card_response("http://origin:9999/a2a");
        let out = run(&response[..response.len() - 5]).await;
        assert!(
            out.starts_with(b"HTTP/1.1 502 "),
            "the client took a part of a card for an answer: {}",
            String::from_utf8_lossy(&out)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_card_after_a_chunked_answer_is_rewritten() {
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        let card = fixtures::card_response("http://origin:9999/a2a");
        let out = run_each(&[chunked, &card]).await;
        assert!(
            String::from_utf8_lossy(&out).contains(LOCAL_A2A),
            "an answer changed how the bridge reads the next one"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_card_after_a_long_head_is_rewritten() {
        let card = fixtures::card_response("http://origin:9999/a2a");
        // hyper takes each head up to 408 KiB, and it can take one of nearly 2 times that size.
        for (pad, status) in [(65 << 10, "200 OK"), (1 << 20, "502 Bad Gateway")] {
            let pad = "a".repeat(pad);
            let long = format!("HTTP/1.1 200 OK\r\nX-Pad: {pad}\r\nContent-Length: 2\r\n\r\nok");
            let out = run_each(&[long.as_bytes(), &card]).await;
            let text = String::from_utf8_lossy(&out);
            assert!(
                text.starts_with(&format!("HTTP/1.1 {status}")),
                "a head of {} bytes: {}",
                long.len(),
                &text[..60]
            );
            assert!(text.contains(LOCAL_A2A), "the next answer is a card");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_chunked_card_is_rewritten() {
        let body = r#"{"protocolVersion":"0.3.0","url":"http://origin:9999/a2a"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
            body.len()
        );
        let out = run(response.as_bytes()).await;
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains(LOCAL_A2A),
            "the card keeps its address: {text}"
        );
        assert!(
            !text.to_ascii_lowercase().contains("transfer-encoding"),
            "a length and chunks at once are 2 answers for 1 body: {text}"
        );
    }

    #[test]
    fn rewrite_url_leaves_non_http_targets_alone() {
        assert_eq!(
            super::rewrite_url(GRPC_ORIGIN, LOCAL_BASE),
            None,
            "a non-http origin is not rewritten"
        );
        assert_eq!(
            super::rewrite_url(HTTP_ORIGIN, LOCAL_BASE).as_deref(),
            Some(LOCAL_BASE),
            "an http origin is rewritten to the local base"
        );
        assert_eq!(
            super::rewrite_url(HTTPS_PATH_ORIGIN, LOCAL_BASE).as_deref(),
            Some(LOCAL_PATH),
            "the query and path survive the rewrite"
        );
    }
}

#[cfg(test)]
mod properties {
    use habilis_network_property::Property;

    use crate::property_input;

    const LOCAL_BASE: &str = "http://127.0.0.1:8080";

    /// A card that changes has no address of the origin, and no body panics the rewriter.
    #[test]
    fn prop_a_card_loses_the_address_of_the_origin_and_no_body_panics() {
        let mut rewritten = 0_u32;
        Property::new(4096).check(|input| {
            let path = habilis_network_property::unicode_text(input, 0..=8)?;
            let url = format!("https://origin:9999/{path}");
            let (card, at) = if input.arbitrary()? {
                (serde_json::json!({"url": url, "skills": []}), "/url")
            } else {
                let interfaces = [serde_json::json!({ "url": url })];
                let card = serde_json::json!({"supportedInterfaces": interfaces, "skills": []});
                (card, "/supportedInterfaces/0/url")
            };
            let body = property_input::near(input, &card.to_string())?;

            let answer = super::rewrite_card_body(body.as_bytes(), LOCAL_BASE);
            if let Some(answer) = answer {
                rewritten += 1;
                let shown: serde_json::Value =
                    serde_json::from_slice(&answer).expect("a rewritten card is JSON");
                let address = shown
                    .pointer(at)
                    .and_then(serde_json::Value::as_str)
                    .expect("only a card with an address changes");
                assert!(
                    address.starts_with(LOCAL_BASE),
                    "a client would skip the bridge: {address}"
                );
            }
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(
            rewritten >= floor,
            "too few cards were rewritten: {rewritten}"
        );
    }
}
