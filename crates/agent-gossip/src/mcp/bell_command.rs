use habilis_network::protocol::{MeshId, Nickname};

use super::shell_word::{shell_word, this_program};

/// The bell outlives a harness that stops a background command at 2 hours: it ends first, as a
/// quiet ring, and the agent arms it again.
const BELL_MAX_SECS: u64 = 7000;

/// A topic gossip is public, so a burst of strangers joining at once would ring the bell for each
/// of them. The wait lets the first burst settle into one ring.
pub(crate) const TOPIC_SETTLE_SECS: u64 = 5;

/// The shell command that blocks until the room holds a message no read has served, then exits.
/// Its output is discarded: its exit is the signal, and `fetch_messages` reads the content. The
/// path is this binary's own, the one that survives an upgrade, so a harness whose `PATH` lacks it
/// still runs the same build, and a bell armed for hours outlives a `brew upgrade`.
pub(crate) fn bell_command(
    gossip: &MeshId,
    nickname: &Nickname,
    settle_secs: Option<u64>,
) -> String {
    let mut words = vec![shell_word(&this_program())];
    if let Some(base) = crate::runtime_base::override_path() {
        words.push("--runtime-base".to_owned());
        words.push(shell_word(&base.display().to_string()));
    }
    words.push("poll".to_owned());
    words.push("--gossip".to_owned());
    words.push(shell_word(gossip.as_str()));
    words.push("--nickname".to_owned());
    words.push(shell_word(nickname.as_str()));
    words.push("--long".to_owned());
    if let Some(secs) = settle_secs {
        words.push("--settle-secs".to_owned());
        words.push(secs.to_string());
    }
    words.push("--max-secs".to_owned());
    words.push(BELL_MAX_SECS.to_string());
    format!("{} > /dev/null 2>&1", words.join(" "))
}
