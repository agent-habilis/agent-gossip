use serde::Serialize;

/// A validated "this binary is out of date" answer. Every field comes from a
/// checked parse, and `display` is built from them once, so a caller that
/// prints it cannot print text the server made up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct UpdateNotice {
    current: String,
    latest: String,
    url: String,
    display: String,
}

impl UpdateNotice {
    pub(super) fn new(current: &str, latest: &str, url: &str) -> Self {
        Self {
            current: current.to_owned(),
            latest: latest.to_owned(),
            url: url.to_owned(),
            display: format!(
                "⚠️ agent-gossip {current} is out of date (latest {latest}). Update: {url}"
            ),
        }
    }

    pub(crate) fn display(&self) -> &str {
        &self.display
    }
}

#[cfg(test)]
mod tests {
    use super::UpdateNotice;

    #[test]
    fn display_names_both_versions_and_the_link() {
        let notice = UpdateNotice::new(
            "0.20.2",
            "0.21.0",
            "https://agent-gossip.com/docs/updating/",
        );
        assert_eq!(
            notice.display(),
            "⚠️ agent-gossip 0.20.2 is out of date (latest 0.21.0). Update: https://agent-gossip.com/docs/updating/",
            "the line names the running version, the latest one and the page"
        );
    }

    #[test]
    fn serializes_the_display_beside_the_fields() {
        let notice = UpdateNotice::new(
            "0.20.2",
            "0.21.0",
            "https://agent-gossip.com/docs/updating/",
        );
        let json = serde_json::to_value(&notice).expect("plain strings serialize");
        assert_eq!(json["current"], "0.20.2", "the running version");
        assert_eq!(json["latest"], "0.21.0", "the latest version");
        assert_eq!(
            json["url"], "https://agent-gossip.com/docs/updating/",
            "the page of the update docs"
        );
        assert_eq!(
            json["display"],
            notice.display(),
            "the line a client prints is in the JSON"
        );
    }
}
