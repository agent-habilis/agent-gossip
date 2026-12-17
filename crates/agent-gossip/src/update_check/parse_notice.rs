use serde::Deserialize;

use super::update_notice::UpdateNotice;

/// Where every update link must point; the server returns the page, so a
/// binary never bakes it in, but it never follows the server off this site.
const DOCS_PREFIX: &str = "https://agent-gossip.com/";

#[derive(Deserialize)]
struct Answer {
    latest: String,
    outdated: bool,
    url: String,
}

fn is_number(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
}

/// X.Y.Z of ASCII digits and nothing else.
fn is_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3 && parts.iter().all(|part| is_number(part))
}

/// An https link on this site made of printable ASCII only: no whitespace, no
/// control character and so no ANSI escape that could rewrite the terminal.
fn is_docs_url(text: &str) -> bool {
    text.starts_with(DOCS_PREFIX) && text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The notice an answer carries, or `None` for anything that is not a valid
/// "out of date" answer: bad JSON, a missing field, `outdated: false`, a
/// `latest` that is not X.Y.Z, or a `url` off this site.
pub(super) fn parse_notice(current: &str, body: &[u8]) -> Option<UpdateNotice> {
    let answer: Answer = serde_json::from_slice(body).ok()?;
    if !answer.outdated || !is_version(&answer.latest) || !is_docs_url(&answer.url) {
        return None;
    }
    Some(UpdateNotice::new(current, &answer.latest, &answer.url))
}

#[cfg(test)]
mod tests {
    use super::parse_notice;

    const DOCS: &str = "https://agent-gossip.com/docs/updating/";

    /// An answer as the server writes it, with each field open to a test. `url` and `latest` are
    /// JSON text, so a test can put an escape in them.
    fn answer(latest: &str, outdated: bool, url: &str) -> String {
        format!(r#"{{"latest":"{latest}","outdated":{outdated},"url":"{url}"}}"#)
    }

    #[test]
    fn a_valid_outdated_answer_gives_a_notice() {
        let body = answer("0.21.0", true, DOCS);
        let notice = parse_notice("0.20.2", body.as_bytes()).expect("a valid answer parses");
        assert!(notice.display().contains("0.20.2"), "{}", notice.display());
        assert!(notice.display().contains("0.21.0"), "{}", notice.display());
    }

    #[test]
    fn an_up_to_date_answer_gives_none() {
        let body = answer("0.21.0", false, DOCS);
        assert_eq!(
            parse_notice("0.21.0", body.as_bytes()),
            None,
            "an answer that says up to date gives no notice"
        );
    }

    #[test]
    fn a_missing_field_or_bad_json_gives_none() {
        for body in [
            r#"{"latest":"0.21.0","outdated":true}"#,
            r#"{"outdated":true,"url":"https://agent-gossip.com/x"}"#,
            r#"{"latest":"0.21.0","url":"https://agent-gossip.com/x"}"#,
            "not json",
            "",
            "null",
        ] {
            assert_eq!(parse_notice("0.20.2", body.as_bytes()), None, "{body}");
        }
    }

    #[test]
    fn a_latest_that_is_not_x_y_z_gives_none() {
        for latest in [
            "0.21",
            "0.21.0.1",
            "v0.21.0",
            "0.21.0-rc1",
            "a.b.c",
            "",
            r"0.21.\u0660",
            "0..1",
        ] {
            let body = answer(latest, true, DOCS);
            assert_eq!(parse_notice("0.20.2", body.as_bytes()), None, "{latest:?}");
        }
    }

    #[test]
    fn a_url_off_the_site_or_not_https_gives_none() {
        for url in [
            "http://agent-gossip.com/docs/updating/",
            "https://evil.example/docs/updating/",
            "https://agent-gossip.com.evil.example/",
            "https://agent-gossip.com",
            "//agent-gossip.com/",
            "",
        ] {
            let body = answer("0.21.0", true, url);
            assert_eq!(parse_notice("0.20.2", body.as_bytes()), None, "{url:?}");
        }
    }

    #[test]
    fn a_url_with_a_control_character_or_whitespace_gives_none() {
        for url in [
            r"https://agent-gossip.com/\u001b[2Jx",
            r"https://agent-gossip.com/a\nb",
            "https://agent-gossip.com/a b",
            r"https://agent-gossip.com/a\tb",
            r"https://agent-gossip.com/a\u0007",
            r"https://agent-gossip.com/\u00e9",
            r"https://agent-gossip.com/\u202e",
        ] {
            let body = answer("0.21.0", true, url);
            assert_eq!(parse_notice("0.20.2", body.as_bytes()), None, "{url:?}");
        }
    }
}
