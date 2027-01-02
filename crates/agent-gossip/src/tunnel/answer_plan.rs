use hyper::StatusCode;
use hyper::body::SizeHint;

/// Cap on a held answer. A real Agent Card is a few KB; anything larger is not a card and streams.
pub(super) const MAX_CARD_BYTES: u64 = 1024 * 1024;

/// What the bridge does with an answer of the origin, from its head alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AnswerPlan {
    /// The connection stops being HTTP: copy raw bytes from here on.
    Upgrade,
    /// The origin changed the protocol of a client that did not ask for it.
    Refuse,
    /// It can be a card, so its body is read before any of it goes out.
    Hold,
    Stream,
}

impl AnswerPlan {
    pub(super) fn of(status: StatusCode, upgrade_asked: bool, can_be_card: bool) -> Self {
        if status == StatusCode::SWITCHING_PROTOCOLS {
            return if upgrade_asked {
                Self::Upgrade
            } else {
                Self::Refuse
            };
        }
        if can_be_card {
            Self::Hold
        } else {
            Self::Stream
        }
    }
}

/// The paths at which A2A puts an Agent Card alone. An origin can serve them below a prefix.
const CARD_PATHS: [&str; 2] = ["/.well-known/agent-card.json", "/extendedAgentCard"];

/// Whether the answer to a request for `path` can be an Agent Card, alone or in a JSON-RPC answer.
///
/// A body with no length can be a stream that stays open for hours, so it counts only at a path of a
/// card. A stream of JSON values has a type of its own, such as `application/jsonl`, and never counts.
pub(super) fn can_be_card(path: &str, content_type: Option<&str>, body: &SizeHint) -> bool {
    let essence = content_type.and_then(|value| value.split(';').next());
    let json = essence.is_some_and(|it| it.trim().eq_ignore_ascii_case("application/json"));
    let fits: bool = match body.exact() {
        Some(length) => (1..=MAX_CARD_BYTES).contains(&length),
        None => CARD_PATHS.iter().any(|card| path.ends_with(card)),
    };
    json && fits
}

#[cfg(test)]
mod tests {
    use hyper::StatusCode;
    use hyper::body::SizeHint;

    use super::{AnswerPlan, MAX_CARD_BYTES, can_be_card};

    const CARD: &str = "/.well-known/agent-card.json";

    #[test]
    fn a_body_with_no_length_can_be_a_card_only_at_the_path_of_one() {
        let json = Some("application/json");
        for (path, content_type, length, expected) in [
            ("/", json, Some(0), false),
            ("/", json, Some(1), true),
            ("/", json, Some(MAX_CARD_BYTES), true),
            ("/", json, Some(MAX_CARD_BYTES + 1), false),
            ("/", json, None, false),
            ("/message:stream", json, None, false),
            (CARD, json, None, true),
            ("/tenant/.well-known/agent-card.json", json, None, true),
            ("/extendedAgentCard", json, None, true),
            // A2A 1.0 serves no card here.
            ("/.well-known/agent.json", json, None, false),
            (CARD, json, Some(MAX_CARD_BYTES + 1), false),
            ("/", Some("application/json; charset=utf-8"), Some(1), true),
            (CARD, Some("APPLICATION/JSON"), None, true),
            (CARD, Some("application/jsonl"), None, false),
            (CARD, Some("application/json-seq"), Some(1), false),
            (CARD, Some("application/x-ndjson"), None, false),
            (CARD, Some("text/event-stream"), None, false),
            (CARD, None, Some(1), false),
        ] {
            let body = length.map_or_else(SizeHint::new, SizeHint::with_exact);
            assert_eq!(
                can_be_card(path, content_type, &body),
                expected,
                "{path}, {content_type:?}, {length:?}"
            );
        }
    }

    #[test]
    fn only_an_answer_that_can_be_a_card_is_held() {
        for status in [StatusCode::OK, StatusCode::NOT_FOUND] {
            for asked in [false, true] {
                let plan = |card| AnswerPlan::of(status, asked, card);
                assert_eq!(plan(true), AnswerPlan::Hold, "{status}, {asked}");
                assert_eq!(plan(false), AnswerPlan::Stream, "{status}, {asked}");
            }
        }
    }

    #[test]
    fn a_101_changes_the_protocol_only_for_a_client_that_asked() {
        for card in [false, true] {
            let plan = |asked| AnswerPlan::of(StatusCode::SWITCHING_PROTOCOLS, asked, card);
            assert_eq!(plan(true), AnswerPlan::Upgrade, "card {card}");
            assert_eq!(plan(false), AnswerPlan::Refuse, "card {card}");
        }
    }
}
