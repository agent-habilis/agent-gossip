use super::simple_event::DISPLAY_GLYPH;

/// Whether `ch` shows nothing: the Unicode property `Default_Ignorable_Code_Point`, which holds
/// the bidi controls and the tag block, plus the object replacement character.
fn is_hidden(ch: char) -> bool {
    matches!(
        ch,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fff8}'
            | '\u{fffc}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// `line` with no hidden code point, so that an agent reads what its user sees. Each string of a
/// line that holds peer text goes through here. The glyph of a display line has a selector that
/// this node writes, so the glyph stays.
pub(crate) fn visible_text(line: &str) -> String {
    let shown = |part: &str| part.chars().filter(|ch| !is_hidden(*ch)).collect();
    let parts: Vec<String> = line.split(DISPLAY_GLYPH).map(shown).collect();
    parts.join(DISPLAY_GLYPH)
}
