use habilis_network::protocol::Nickname;

use super::tool_error::ToolError;

pub(crate) fn parse_peer(raw: &str) -> Result<Nickname, ToolError> {
    let trimmed = raw.trim();
    let bare = trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .map_or(trimmed, str::trim);
    Nickname::try_new(bare)
        .map_err(|error| ToolError::bad_argument(format!("invalid peer: {error}")))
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
