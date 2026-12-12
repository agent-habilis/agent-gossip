use unicode_general_category::{GeneralCategory, get_general_category};

/// The most characters of one peer value that a `display` line holds. A longer value stays whole in
/// the JSON fields of its event.
const DISPLAY_CHARS_MAX: usize = 4000;

/// A peer value as part of a `display` line, which an agent shows verbatim. The value cannot start a
/// line, move the cursor, reorder the text around it, open with the glyph of a real line, carry
/// characters that only a machine reads, or leave the markdown span or table cell that it is in.
pub(super) fn peer_text(text: &str) -> String {
    let mut chars = text.chars();
    let mut shown = String::new();
    for character in chars.by_ref().take(DISPLAY_CHARS_MAX) {
        push_inline(&mut shown, character);
    }
    match chars.count() {
        0 => shown,
        cut => format!("{shown}… [{cut} more characters]"),
    }
}

fn push_inline(shown: &mut String, character: char) {
    match character {
        '\n' | '\r' | '\u{2028}' | '\u{2029}' => shown.push('⏎'),
        // The glyphs open a real line or look like one that does; the rest reorder text
        // (bidirectional controls).
        '\u{1f4ac}'
        | '\u{1f4ad}'
        | '\u{1f5e8}'
        | '\u{1f5ef}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{061c}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => shown.push('\u{fffd}'),
        blank if is_blank(blank) => {
            if !shown.ends_with(' ') {
                shown.push(' ');
            }
        }
        control if control.is_control() => shown.push('\u{fffd}'),
        unseen if is_unseen(unseen) => {}
        // A backslash does not escape a backtick inside a code span, so a look-alike stands for it.
        '`' => shown.push('\u{2cb}'),
        markup @ ('\\' | '[' | ']' | '<' | '|') => {
            shown.push('\\');
            shown.push(markup);
        }
        other => shown.push(other),
    }
}

/// A space, or a letter or symbol that draws nothing: a long run of them wraps to a line that looks
/// new.
fn is_blank(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
        )
}

/// A variation selector, or a character with no glyph of its own: format, private use or unassigned.
fn is_unseen(character: char) -> bool {
    matches!(
        character,
        '\u{180b}'..='\u{180d}' | '\u{180f}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}'
    ) || matches!(
        get_general_category(character),
        GeneralCategory::Format | GeneralCategory::PrivateUse | GeneralCategory::Unassigned
    )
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
    fn a_character_with_no_glyph_is_dropped() {
        let hidden = "\u{e0001}\u{e0041}\u{e007f}\u{200b}\u{200c}\u{200d}\u{2060}\u{2064}\u{feff}\u{ad}\u{fe0f}\u{e0100}\u{180b}\u{fff9}\u{fffb}\u{e000}\u{fdd0}";
        assert_eq!(
            peer_text(&format!("a{hidden}b")),
            "ab",
            "a reader does not see these, and an agent reads them"
        );
    }

    #[test]
    fn markdown_that_leaves_its_place_is_neutral() {
        assert_eq!(
            peer_text(r"`x` ![i](u) <b> a|b \[t]"),
            r"ˋxˋ !\[i\](u) \<b> a\|b \\\[t\]",
            "a code span, a link, a tag and a table cell stay closed"
        );
    }

    #[test]
    fn a_run_of_spaces_is_one_space() {
        assert_eq!(
            peer_text("a     \t\u{a0}\u{3000}\u{2800}\u{3164}  b"),
            "a b",
            "a long run wraps to a line that looks new"
        );
    }

    #[test]
    fn each_glyph_of_the_display_prefix_family_is_replaced() {
        assert_eq!(
            peer_text("\u{1f5e8}\u{1f4ad}\u{1f5ef}"),
            "\u{fffd}\u{fffd}\u{fffd}",
            "each looks like the start of a real line"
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
