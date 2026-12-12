/// The most characters of one peer value that a `display` line holds. A longer value stays whole in
/// the JSON fields of its event.
const DISPLAY_CHARS_MAX: usize = 4000;

/// A peer value as part of a `display` line, which an agent shows verbatim. The value cannot start a
/// line, move the cursor, reorder the text around it, or open with the glyph of a real line.
pub(super) fn peer_text(text: &str) -> String {
    let mut chars = text.chars();
    let shown: String = chars.by_ref().take(DISPLAY_CHARS_MAX).map(inline).collect();
    match chars.count() {
        0 => shown,
        cut => format!("{shown}… [{cut} more characters]"),
    }
}

fn inline(character: char) -> char {
    match character {
        '\n' | '\r' | '\u{2028}' | '\u{2029}' => '⏎',
        // The speech balloon opens each real line; the rest reorder text (bidirectional controls).
        '\u{1f4ac}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{061c}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => '\u{fffd}',
        other if other.is_control() => '\u{fffd}',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::{DISPLAY_CHARS_MAX, peer_text};

    #[test]
    fn a_peer_value_stays_on_its_line() {
        let shown = peer_text("a\nb\rc\u{2028}d\u{1b}e\u{9b}f\u{202e}g\u{1f4ac}h");
        assert_eq!(
            shown, "a⏎b⏎c⏎d\u{fffd}e\u{fffd}f\u{fffd}g\u{fffd}h",
            "an agent shows the line as it is"
        );
    }

    #[test]
    fn a_long_peer_value_is_cut_and_counted() {
        let shown = peer_text(&"x".repeat(10 * DISPLAY_CHARS_MAX));
        let kept = "x".repeat(DISPLAY_CHARS_MAX);
        let rest = 9 * DISPLAY_CHARS_MAX;
        assert_eq!(
            shown,
            format!("{kept}… [{rest} more characters]"),
            "the reader must know that the line is not whole"
        );
    }

    #[test]
    fn a_value_at_the_cap_is_whole() {
        let text = "é".repeat(DISPLAY_CHARS_MAX);
        assert_eq!(
            peer_text(&text),
            text,
            "the cap counts characters, not bytes"
        );
    }
}
