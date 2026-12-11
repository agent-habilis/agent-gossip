use habilis_network::protocol::{MeshId, Nickname};

use crate::cli::plug_bin::PlugBin;

/// The bell outlives a harness that stops a background command at 2 hours: it ends first, as a
/// quiet ring, and the agent arms it again.
const BELL_MAX_SECS: u64 = 7000;

/// A topic gossip is public, so a burst of strangers joining at once would ring the bell for each
/// of them. The wait lets the first burst settle into one ring.
pub(crate) const TOPIC_SETTLE_SECS: u64 = 5;

/// The shell command that blocks until the room holds a message no read has served, then exits.
/// Its output is discarded: its exit is the signal, and `fetch_messages` reads the content. The
/// path is this binary's own, the one that survives an upgrade (see [`PlugBin`]), so a harness
/// whose `PATH` lacks it still runs the same build, and a bell armed for hours outlives a
/// `brew upgrade`.
pub(crate) fn bell_command(
    gossip: &MeshId,
    nickname: &Nickname,
    settle_secs: Option<u64>,
) -> String {
    let exe = PlugBin::resolve()
        .map_or_else(|_| "agent-gossip".to_owned(), |bin| bin.as_str().to_owned());
    let mut words = vec![shell_quote(&exe)];
    if let Some(base) = crate::runtime_base::override_path() {
        words.push("--runtime-base".to_owned());
        words.push(shell_quote(&base.display().to_string()));
    }
    words.push("poll".to_owned());
    words.push("--gossip".to_owned());
    words.push(shell_quote(gossip.as_str()));
    words.push("--nickname".to_owned());
    words.push(shell_quote(nickname.as_str()));
    words.push("--long".to_owned());
    if let Some(secs) = settle_secs {
        words.push("--settle-secs".to_owned());
        words.push(secs.to_string());
    }
    words.push("--max-secs".to_owned());
    words.push(BELL_MAX_SECS.to_string());
    format!("{} > /dev/null 2>&1", words.join(" "))
}

/// A path with a space or a quote stays one word. Single quotes keep every other byte literal.
fn shell_quote(word: &str) -> String {
    let plain = word
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:@%+=,".contains(&byte));
    if plain && !word.is_empty() {
        return word.to_owned();
    }
    let pieces: Vec<&str> = word.split('\'').collect();
    format!("'{}'", pieces.join(r"'\''"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_path_with_a_space_or_a_quote_stays_one_shell_word() {
        assert_eq!(
            super::shell_quote("/opt/homebrew/bin/agent-gossip"),
            "/opt/homebrew/bin/agent-gossip",
            "a plain path needs no quotes"
        );
        assert_eq!(
            super::shell_quote("/Users/a b/bin"),
            "'/Users/a b/bin'",
            "a space would split the path in 2 words"
        );
        assert_eq!(
            super::shell_quote("it's"),
            r"'it'\''s'",
            "a quote would end the quoted word early"
        );
    }
}
