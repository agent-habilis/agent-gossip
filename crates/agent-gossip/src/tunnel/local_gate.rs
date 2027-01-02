use habilis_network::protocol::ct_eq;
use hyper::HeaderMap;
use hyper::header::{HOST, HeaderValue, ORIGIN};

use super::SECRET_LEN;

/// The header a local client presents to prove it was told the bridge's token.
///
/// Deliberately not `Authorization`: the bridge is a transport, and the A2A
/// server behind the exposer may want that header for its own auth. A custom
/// name also means a browser cannot send it without a preflight, which fails.
pub(super) const TOKEN_HEADER: &str = "x-agent-gossip-token";

/// Why a local request was refused, as the reason line the client is told.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refusal(pub(super) &'static str);

/// The local half of the bridge's access control.
///
/// The bridge presents the ticket credential on the client's behalf
/// (`bridge::forward_one`), so an ungated port hands the ticket-holder's
/// access to whoever opens a TCP connection to it. That is any other process on
/// the machine, and any page the user visits while the bridge is up: a `fetch`
/// with a CORS-safelisted content type fires no preflight, so the write lands
/// even though the response is opaque.
pub(super) struct LocalGate {
    /// The `host:port` this bridge bound. Pinning `Host` to it is what defeats
    /// DNS rebinding — the trick that turns a page's blind cross-origin write
    /// into a readable exchange by making the attacker's origin match ours.
    authority: String,
    /// `None` under `--allow-anonymous`, which drops only the token check.
    token: Option<[u8; SECRET_LEN]>,
}

impl LocalGate {
    /// A gate for a bridge bound at `authority` (`host:port`), minting a fresh
    /// token unless `anonymous`. Returns the gate and the token to print, if any.
    pub(super) fn new(authority: String, anonymous: bool) -> (Self, Option<String>) {
        use std::fmt::Write as _;

        if anonymous {
            return (
                Self {
                    authority,
                    token: None,
                },
                None,
            );
        }
        let raw: [u8; SECRET_LEN] = rand::random();
        let hex = raw.iter().fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        });
        (
            Self {
                authority,
                token: Some(raw),
            },
            Some(hex),
        )
    }

    /// Screen the headers of one request. A request that passes has no token header any more: it is
    /// ours, not the origin's.
    pub(super) fn screen(&self, headers: &mut HeaderMap) -> Result<(), Refusal> {
        // No A2A SDK sends `Origin`; a browser always does on a cross-origin
        // request, and cannot suppress it. Its presence is the tell.
        if headers.contains_key(ORIGIN) {
            return Err(Refusal("cross-origin requests are refused"));
        }
        // Two `Host` headers let a proxy and an origin disagree about the
        // target — request smuggling's opening move.
        let hosts: Vec<&HeaderValue> = headers.get_all(HOST).iter().collect();
        let [host] = hosts[..] else {
            return Err(Refusal("exactly one host header is required"));
        };
        if !host.to_str().is_ok_and(|host| self.host_matches(host)) {
            return Err(Refusal("host does not match the bridge address"));
        }
        let presented: Vec<&HeaderValue> = headers.get_all(TOKEN_HEADER).iter().collect();
        self.check_token(&presented)?;
        headers.remove(TOKEN_HEADER);
        Ok(())
    }

    fn check_token(&self, presented: &[&HeaderValue]) -> Result<(), Refusal> {
        let Some(expected) = self.token.as_ref() else {
            return Ok(());
        };
        let [presented] = *presented else {
            return Err(if presented.is_empty() {
                Refusal("missing bridge token")
            } else {
                Refusal("duplicate token header")
            });
        };
        let presented = presented.to_str().ok().and_then(decode_token);
        let presented = presented.ok_or(Refusal("malformed bridge token"))?;
        if ct_eq(expected, &presented) {
            Ok(())
        } else {
            Err(Refusal("invalid bridge token"))
        }
    }

    /// `localhost` is the same machine by every resolver, so accepting it
    /// alongside the bound address costs nothing a rebinding attack can use.
    fn host_matches(&self, host: &str) -> bool {
        if host == self.authority {
            return true;
        }
        match (host.rsplit_once(':'), self.authority.rsplit_once(':')) {
            (Some(("localhost", port)), Some((_, expected))) => port == expected,
            _ => false,
        }
    }
}

fn decode_token(hex: &str) -> Option<[u8; SECRET_LEN]> {
    if hex.len() != SECRET_LEN * 2 {
        return None;
    }
    let mut out = [0u8; SECRET_LEN];
    let (pairs, _): (&[[u8; 2]], &[u8]) = hex.as_bytes().as_chunks();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let pair = std::str::from_utf8(pair.as_slice()).ok()?;
        *slot = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use hyper::HeaderMap;
    use hyper::header::{HeaderName, HeaderValue};

    use super::{LocalGate, Refusal, TOKEN_HEADER};

    /// Screen the headers of `head`, and give the head with the lines of the headers that are left.
    fn screen(gate: &LocalGate, head: &str) -> Result<String, Refusal> {
        let (request_line, lines) = head.split_once("\r\n").expect("a head has headers");
        let named = lines.split("\r\n").map(|line| {
            let (name, value) = line.split_once(':').expect("a header has a colon");
            let name: HeaderName = name.parse().expect("the test names are valid");
            (name, value.trim(), line)
        });
        let named: Vec<(HeaderName, &str, &str)> = named.collect();
        let mut headers = HeaderMap::new();
        for (name, value, _) in &named {
            let value: HeaderValue = value.parse().expect("the test values are valid");
            headers.append(name, value);
        }
        gate.screen(&mut headers)?;
        let mut kept = format!("{request_line}\r\n");
        for (_, _, line) in named.iter().filter(|(name, ..)| headers.contains_key(name)) {
            kept.push_str(line);
            kept.push_str("\r\n");
        }
        kept.push_str("\r\n");
        Ok(kept)
    }

    fn gated() -> (LocalGate, String) {
        let (gate, token) = LocalGate::new("127.0.0.1:7777".to_owned(), false);
        (gate, token.expect("a gated bridge mints a token"))
    }

    fn head(extra: &str) -> String {
        format!("POST /message HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}")
    }

    #[test]
    fn a_request_with_the_token_passes_and_the_token_is_not_forwarded() {
        let (gate, token) = gated();
        let forwarded = screen(
            &gate,
            &head(&format!("{TOKEN_HEADER}: {token}\r\nContent-Length: 0")),
        )
        .expect("a tokened request passes");
        assert!(
            forwarded.starts_with("POST /message HTTP/1.1\r\n"),
            "a forwarded request starts with its request line"
        );
        assert!(
            forwarded.contains("Content-Length: 0\r\n"),
            "a forwarded request declares a zero length body"
        );
        assert!(
            !forwarded.to_ascii_lowercase().contains(TOKEN_HEADER),
            "the bridge's own token must not reach the origin: {forwarded}"
        );
        assert!(
            forwarded.ends_with("\r\n\r\n"),
            "a forwarded request ends after its headers"
        );
    }

    #[test]
    fn a_request_without_the_token_is_refused() {
        let (gate, _) = gated();
        assert_eq!(
            screen(&gate, &head("Content-Length: 0")),
            Err(Refusal("missing bridge token")),
            "a request without the token is refused as missing"
        );
    }

    #[test]
    fn a_wrong_token_is_refused() {
        let (gate, _) = gated();
        let wrong = "00".repeat(32);
        assert_eq!(
            screen(&gate, &head(&format!("{TOKEN_HEADER}: {wrong}"))),
            Err(Refusal("invalid bridge token")),
            "a wrong token is refused as invalid"
        );
        assert_eq!(
            screen(&gate, &head(&format!("{TOKEN_HEADER}: nothex"))),
            Err(Refusal("malformed bridge token")),
            "a malformed token is refused as malformed"
        );
    }

    /// The browser half: a page's `fetch` always carries `Origin`, and it
    /// cannot omit it. Refusing on sight closes that path whatever the token
    /// setting, which is why anonymous mode drops only the token check.
    #[test]
    fn an_origin_header_is_refused_even_anonymously() {
        let (gate, token) = gated();
        assert_eq!(
            screen(
                &gate,
                &head(&format!(
                    "Origin: https://evil.example\r\n{TOKEN_HEADER}: {token}"
                ))
            ),
            Err(Refusal("cross-origin requests are refused")),
            "an origin header is refused even with a valid token"
        );

        let (anon, minted) = LocalGate::new("127.0.0.1:7777".to_owned(), true);
        assert!(minted.is_none(), "anonymous mode mints no token");
        assert!(
            screen(&anon, &head("Content-Length: 0")).is_ok(),
            "anonymous mode still serves a plain client"
        );
        assert_eq!(
            screen(&anon, &head("Origin: https://evil.example")),
            Err(Refusal("cross-origin requests are refused")),
            "an origin header is refused in anonymous mode"
        );
    }

    /// DNS rebinding: the page keeps its own origin and points the name at
    /// 127.0.0.1, so `Origin` looks same-origin and the response is readable.
    /// The `Host` it sends is the attacker's name, which is the tell.
    #[test]
    fn a_rebound_host_is_refused() {
        let (gate, token) = gated();
        let rebound =
            format!("POST /message HTTP/1.1\r\nHost: evil.example:7777\r\n{TOKEN_HEADER}: {token}");
        assert_eq!(
            screen(&gate, &rebound),
            Err(Refusal("host does not match the bridge address")),
            "a page on an attacker name could read responses through DNS rebinding"
        );

        // `localhost` on the bridge's own port is the same machine.
        let localhost =
            format!("POST /message HTTP/1.1\r\nHost: localhost:7777\r\n{TOKEN_HEADER}: {token}");
        assert!(
            screen(&gate, &localhost).is_ok(),
            "localhost on the bridge port is accepted"
        );
    }

    #[test]
    fn a_head_without_exactly_one_host_is_refused() {
        let (gate, token) = gated();
        let none = format!("GET / HTTP/1.1\r\n{TOKEN_HEADER}: {token}");
        assert_eq!(
            screen(&gate, &none),
            Err(Refusal("exactly one host header is required")),
            "a missing or duplicate Host header can hide a smuggled request"
        );
        let two = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nHost: 127.0.0.1:7777\r\n{TOKEN_HEADER}: {token}"
        );
        assert_eq!(
            screen(&gate, &two),
            Err(Refusal("exactly one host header is required")),
            "a head with two hosts is refused"
        );
    }
}

#[cfg(test)]
mod properties {
    use arbitrary::{Result, Unstructured};
    use habilis_network_property::Property;
    use hyper::header::{HOST, HeaderMap, HeaderName, HeaderValue, ORIGIN};

    use super::{LocalGate, TOKEN_HEADER};
    use crate::property_input;

    const AUTHORITY: &str = "127.0.0.1:7777";

    /// 3 of 4 values stay whole, so that enough requests pass the gate.
    fn sent_header(
        input: &mut Unstructured<'_>,
        name: HeaderName,
        value: &str,
    ) -> Result<Option<(HeaderName, HeaderValue)>> {
        let value = if input.ratio(3_u8, 4_u8)? {
            value.to_owned()
        } else {
            property_input::near(input, value)?
        };
        // A value that no header can hold never gets to the gate: hyper refuses the request.
        let value = HeaderValue::from_str(&value).ok();
        Ok(value.map(|value| (name, value)))
    }

    /// No headers that the gate accepts have an `Origin`: it refuses each request with one.
    #[test]
    fn prop_accepted_headers_have_no_token_and_no_origin() {
        let (mut accepted, mut with_token) = (0_u32, 0_u32);
        Property::new(4096).check(|input| {
            let (gate, token) = LocalGate::new(AUTHORITY.to_owned(), input.arbitrary()?);
            let token = token.unwrap_or_else(|| "none".to_owned());
            let token_name = HeaderName::from_static(TOKEN_HEADER);
            let lines = [
                (HOST, AUTHORITY),
                (HOST, "localhost:7777"),
                (HOST, "evil.example"),
                (ORIGIN, "https://evil.example"),
                (token_name.clone(), token.as_str()),
            ];
            let mut headers = HeaderMap::new();
            // 3 of 4 requests start as a client sends them, so that enough pass the gate.
            let mut sent = Vec::new();
            if input.int_in_range(0_u8..=3)? > 0 {
                sent.extend([lines[0].clone(), lines[4].clone()]);
            }
            for _ in 0..input.int_in_range(0_u8..=2)? {
                sent.push(input.choose(&lines)?.clone());
            }
            for (name, value) in sent {
                headers.extend(sent_header(input, name, value)?);
            }
            let had_token = headers.contains_key(&token_name);

            if gate.screen(&mut headers).is_ok() {
                accepted += 1;
                with_token += u32::from(had_token);
                assert!(!headers.contains_key(ORIGIN), "a page got through");
                assert!(
                    !headers.contains_key(&token_name),
                    "the origin would read it"
                );
            }
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(accepted >= floor, "too few requests passed: {accepted}");
        assert!(with_token >= floor, "too few had a token: {with_token}");
    }

    #[test]
    fn prop_no_token_text_panics_the_decoder() {
        let mut tokens = 0_u32;
        Property::new(1024).check(|input| {
            let valid = "0f".repeat(32);
            let text = property_input::near(input, &valid)?;
            if super::decode_token(&text).is_some() {
                tokens += 1;
                assert_eq!(text.len(), 64, "a token of another length: {text:?}");
            }
            let _ = super::decode_token(&habilis_network_property::unicode_text(input, 0..=70)?);
            Ok(())
        });

        let floor = property_input::REACH_FLOOR;
        assert!(tokens >= floor, "too few texts gave a token: {tokens}");
    }
}
