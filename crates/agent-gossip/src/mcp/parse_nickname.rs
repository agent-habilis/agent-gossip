use habilis_network::protocol::Nickname;
use rmcp::model::ErrorData as McpError;

pub(crate) fn parse_nickname(raw: Option<String>) -> Result<Option<Nickname>, McpError> {
    raw.map(|raw| Nickname::try_new(&raw))
        .transpose()
        .map_err(|error| McpError::invalid_params(format!("invalid nickname: {error}"), None))
}

/// Parse the peer a tool addresses. Pushed lines show a peer as `<nick>`, and a model copies the
/// brackets: a nickname can never hold `<` or `>`, so one matching wrapper is dropped.
pub(crate) fn parse_peer(raw: &str) -> Result<Nickname, McpError> {
    let trimmed = raw.trim();
    let bare = trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .map_or(trimmed, str::trim);
    Nickname::try_new(bare)
        .map_err(|error| McpError::invalid_params(format!("invalid peer: {error}"), None))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_peer_copied_with_its_brackets_reads_as_the_bare_nickname() {
        for raw in ["worker", " worker ", "<worker>", " <worker> "] {
            let peer = super::parse_peer(raw)
                .unwrap_or_else(|error| panic!("{raw:?} is refused: {error:?}"));
            assert_eq!(peer.as_str(), "worker", "{raw:?} names the peer worker");
        }
    }

    #[test]
    fn an_unmatched_bracket_is_still_refused() {
        assert!(
            super::parse_peer("<worker").is_err(),
            "only a matching wrapper is dropped"
        );
    }
}
