//! Two [`ScreenBuffer`]s in, the smallest ANSI that gets from one to the
//! other out. Ported from `visage-tui/src/diff/index.ts`.
//!
//! Kept from the original: row-granular skip (an unchanged row emits
//! nothing), prefix/suffix span rewrite within a changed row, erase rather
//! than overwrite for a blank tail, zero bytes when nothing changed.
//! Reversed from `ansi-diff` (the reference the original itself reverses
//! four decisions from): **absolute** cursor positioning
//! (`ESC[row;colH`), not relative — relative positioning desyncs
//! permanently on the first external write or an unexpected wrap, and
//! there is no way to notice or recover. A resize is a full repaint. SGR
//! state is tracked (the "pen"), so a run of same-styled cells costs one
//! escape sequence, not one per cell.

use crate::tui::color::{DEFAULT_COLOR, push_attrs, push_bg, push_fg};
use crate::tui::screen_buffer::ScreenBuffer;
use crate::tui::style::Style;

const ESC: &str = "\u{1b}[";
const CLEAR_LINE: &str = "\u{1b}[0K";
/// Every attribute and color back to the terminal's own defaults.
pub const RESET: &str = "\u{1b}[0m";

fn move_to(x: i32, y: i32) -> String {
    format!("{ESC}{};{}H", y + 1, x + 1)
}

fn clear_screen() -> String {
    format!("{ESC}H{ESC}2J")
}

#[derive(Debug, Clone, Copy)]
struct Pen {
    fg: i32,
    bg: i32,
    attrs: u8,
}

const DEFAULT_PEN: Pen = Pen {
    fg: DEFAULT_COLOR,
    bg: DEFAULT_COLOR,
    attrs: 0,
};

fn is_default(pen: Pen) -> bool {
    pen.fg == DEFAULT_COLOR && pen.bg == DEFAULT_COLOR && pen.attrs == 0
}

/// Diffs `previous` (`None` on the very first frame) against `next`, returning
/// the ANSI bytes that repaint the terminal from one to the other. Empty
/// when nothing changed.
#[must_use]
pub fn diff(previous: Option<&ScreenBuffer>, next: &ScreenBuffer) -> String {
    let full = previous
        .is_none_or(|previous| previous.width != next.width || previous.height != next.height);
    let mut out = String::new();
    let mut pen = DEFAULT_PEN;
    if full {
        out.push_str(RESET);
        out.push_str(&clear_screen());
    }

    let width = next.width;
    for y in 0..next.height {
        let base = usize::try_from(y * width).unwrap_or(0);
        let at = |x: i32| base + usize::try_from(x).unwrap_or(0);
        let span = Span::of(
            width,
            |x| !unchanged(previous, next, at(x), full),
            |x| next.chars[at(x)].is_empty(),
            |x| blank(next, at(x)),
        );
        let Some(Span { left, end, erase }) = span else {
            continue; // whole row unchanged: emit nothing
        };

        out.push_str(&move_to(left, y));
        let mut x = left;
        while x < end {
            let index = base + usize::try_from(x).unwrap_or(0);
            if !next.chars[index].is_empty() {
                let cell = Style {
                    fg: next.fg[index],
                    bg: next.bg[index],
                    attrs: next.attrs[index],
                };
                style(&mut out, &mut pen, cell);
                out.push_str(&next.chars[index]);
            }
            x += 1;
        }

        if erase {
            // EL0 erases with the *current* background on most terminals,
            // so the pen must be reset first or the tail paints in the
            // last-written cell's background.
            if !is_default(pen) {
                out.push_str(RESET);
                pen = DEFAULT_PEN;
            }
            out.push_str(CLEAR_LINE);
        }
    }

    if out.is_empty() {
        return out; // the empty check runs before the trailing RESET below,
        // so a no-change frame is genuinely zero bytes
    }
    if !is_default(pen) {
        out.push_str(RESET);
    }
    out
}

/// What to write of a row: the cells from `left` up to `end`, and then, with `erase`, blanks
/// to the end of the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    left: i32,
    end: i32,
    erase: bool,
}

impl Span {
    /// `None` when no cell of the row changed. `is_second` is for the second cell of a wide
    /// glyph, and `is_blank` for a cell that an erase gives.
    fn of(
        width: i32,
        changed: impl Fn(i32) -> bool,
        is_second: impl Fn(i32) -> bool,
        is_blank: impl Fn(i32) -> bool,
    ) -> Option<Self> {
        let mut left = 0;
        while left < width && !changed(left) {
            left += 1;
        }
        if left == width {
            return None;
        }
        let mut end = width;
        while end > left + 1 && !changed(end - 1) {
            end -= 1;
        }

        // Wide-glyph boundary expansion: a continuation cell at either edge
        // of the changed span pulls the edge onto its lead cell.
        while left > 0 && is_second(left) {
            left -= 1;
        }
        while end < width && is_second(end) {
            end += 1;
        }

        // Trailing-blank scan, in absolute terms — not relative to the changed
        // span, since the span has already been trimmed past blanks that were
        // also blank before.
        let mut tail = width;
        while tail > 0 && is_blank(tail - 1) {
            tail -= 1;
        }
        let erase = tail < end;
        Some(Self {
            left,
            end: if erase { left.max(tail) } else { end },
            erase,
        })
    }
}

#[cfg(kani)]
mod proofs;

fn unchanged(
    previous: Option<&ScreenBuffer>,
    next: &ScreenBuffer,
    index: usize,
    full: bool,
) -> bool {
    let Some(previous) = (if full { None } else { previous }) else {
        // On a full repaint the screen has just been erased, so "unchanged"
        // collapses to "is blank in the default colors" — this is what
        // unifies the first frame with every other one instead of giving
        // it its own code path.
        return blank(next, index);
    };
    previous.chars[index] == next.chars[index]
        && previous.fg[index] == next.fg[index]
        && previous.bg[index] == next.bg[index]
        && previous.attrs[index] == next.attrs[index]
}

fn blank(buffer: &ScreenBuffer, index: usize) -> bool {
    // A continuation cell ("") is NOT blank, so the tail scan stops at one.
    buffer.chars[index] == " "
        && buffer.fg[index] == DEFAULT_COLOR
        && buffer.bg[index] == DEFAULT_COLOR
        && buffer.attrs[index] == 0
}

/// One `ESC[...m` per cell-style change, carrying every changed parameter.
/// `push_attrs` returning `true` means it emitted SGR `0`, which resets
/// colors too — so the pen's color beliefs are invalidated before the
/// fg/bg comparisons, forcing them to be re-emitted.
fn style(out: &mut String, pen: &mut Pen, Style { fg, bg, attrs }: Style) {
    if pen.fg == fg && pen.bg == bg && pen.attrs == attrs {
        return;
    }
    let mut params = Vec::new();
    if push_attrs(&mut params, pen.attrs, attrs) {
        pen.fg = DEFAULT_COLOR;
        pen.bg = DEFAULT_COLOR;
    }
    if pen.fg != fg {
        push_fg(&mut params, fg);
    }
    if pen.bg != bg {
        push_bg(&mut params, bg);
    }
    if !params.is_empty() {
        out.push_str(ESC);
        out.push_str(&params.join(";"));
        out.push('m');
    }
    pen.fg = fg;
    pen.bg = bg;
    pen.attrs = attrs;
}

#[cfg(test)]
mod tests {
    use super::{CLEAR_LINE, RESET, diff};
    use crate::tui::screen_buffer::ScreenBuffer;

    fn set(buffer: &mut ScreenBuffer, x: i32, y: i32, text: &str) {
        let index =
            usize::try_from(y * buffer.width + x).expect("test fixture indices are non-negative");
        buffer.chars[index] = text.to_string();
    }

    #[test]
    fn a_blank_first_frame_is_just_reset_plus_clear_screen() {
        let buffer = ScreenBuffer::new(10, 3);
        let out = diff(None, &buffer);
        assert_eq!(
            out,
            format!("{RESET}{ESC}H{ESC}2J", ESC = "\u{1b}["),
            "a blank first frame is a reset plus clear screen"
        );
    }

    #[test]
    fn two_identical_frames_produce_zero_bytes() {
        let mut old = ScreenBuffer::new(5, 1);
        set(&mut old, 0, 0, "x");
        let new = old.clone();
        assert_eq!(
            diff(Some(&old), &new),
            "",
            "two identical frames produce no bytes"
        );
    }

    #[test]
    fn a_changed_row_moves_the_cursor_absolutely_then_writes_the_span() {
        let old = ScreenBuffer::new(5, 1);
        let mut new = ScreenBuffer::new(5, 1);
        set(&mut new, 2, 0, "x");
        let out = diff(Some(&old), &new);
        assert!(
            out.starts_with("\u{1b}[1;3H"),
            "a changed row moves the cursor absolutely"
        ); // row 1, col 3 (1-based)
        assert!(out.contains('x'), "a changed row writes its changed cell");
    }

    #[test]
    fn a_shortened_line_erases_the_tail_instead_of_overwriting_with_spaces() {
        let mut old = ScreenBuffer::new(5, 1);
        set(&mut old, 0, 0, "h");
        set(&mut old, 1, 0, "e");
        set(&mut old, 2, 0, "l");
        set(&mut old, 3, 0, "l");
        set(&mut old, 4, 0, "o");
        let mut new = ScreenBuffer::new(5, 1);
        set(&mut new, 0, 0, "x");
        set(&mut new, 1, 0, "y");
        // Cells 2..5 are blank in `b`: the tail scan should cover them
        // with one `EL0` instead of three literal space-overwrites.
        let out = diff(Some(&old), &new);
        assert!(out.contains("xy"), "a shortened line writes its new tail");
        assert!(
            out.contains(CLEAR_LINE),
            "a shortened line erases the tail with clear line"
        );
        assert!(
            !out.contains('l'),
            "a shortened line does not write the old tail"
        ); // never emitted as a replacement write
    }

    #[test]
    fn an_unchanged_prefix_is_not_re_emitted_even_when_the_row_changes() {
        // Only the character at column 1 differs; column 0 already reads
        // "h" on screen and must not be rewritten — this is the whole
        // reason the algorithm scans in from both ends instead of
        // rewriting from the first difference to the end of the row.
        let mut old = ScreenBuffer::new(2, 1);
        set(&mut old, 0, 0, "h");
        set(&mut old, 1, 0, "i");
        let mut new = ScreenBuffer::new(2, 1);
        set(&mut new, 0, 0, "h");
        set(&mut new, 1, 0, "o");
        let out = diff(Some(&old), &new);
        assert!(out.contains('o'), "an unchanged prefix is not re-emitted");
        assert!(
            !out.contains('h'),
            "an unchanged prefix does not write the old head"
        ); // unchanged cell, never rewritten
    }

    #[test]
    fn a_run_of_same_styled_cells_emits_one_sgr_sequence() {
        let old = ScreenBuffer::new(3, 1);
        let mut new = ScreenBuffer::new(3, 1);
        for index in 0..3 {
            new.chars[index] = "x".to_string();
            new.fg[index] = 1;
        }
        let out = diff(Some(&old), &new);
        // Exactly one `38...m`-shaped SGR sequence, i.e. one occurrence of
        // the red foreground code, even though three cells changed.
        assert_eq!(
            out.matches("31m").count(),
            1,
            "a run of same-styled cells emits one sgr sequence"
        );
        assert_eq!(
            out.matches('x').count(),
            3,
            "a run of same-styled cells writes three cells"
        );
    }

    #[test]
    fn a_resize_forces_a_full_repaint_even_if_content_matches() {
        let old = ScreenBuffer::new(5, 1);
        let new = ScreenBuffer::new(6, 1); // wider — same logical content, different size
        let out = diff(Some(&old), &new);
        assert!(
            out.starts_with(&format!("{RESET}\u{1b}[H\u{1b}[2J")),
            "a resize forces a full repaint"
        );
    }
}
