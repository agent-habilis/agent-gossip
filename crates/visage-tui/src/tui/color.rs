//! The colors and attributes of a cell, and the SGR codes for them.

/// The default of the terminal (SGR 39/49). The other colors are `0..16`: the
/// named ones of [`crate::style::Color`], in the order of their codes.
pub const DEFAULT_COLOR: i32 = -1;

/// Appends the SGR parameter that selects `color` as a foreground (`base = 30`)
/// or a background (`base = 40`).
fn push(out: &mut Vec<String>, color: i32, base: i32) {
    out.push(code(color, base).to_string());
}

fn code(color: i32, base: i32) -> i32 {
    match color {
        DEFAULT_COLOR => base + 9,
        0..8 => base + color,
        _ => base + 60 + (color - 8),
    }
}

pub fn push_fg(out: &mut Vec<String>, color: i32) {
    push(out, color, 30);
}

pub fn push_bg(out: &mut Vec<String>, color: i32) {
    push(out, color, 40);
}

pub const BOLD: u8 = 1;
pub const DIM: u8 = 2;
pub const ITALIC: u8 = 4;
pub const UNDERLINE: u8 = 8;
pub const INVERSE: u8 = 16;
pub const STRIKE: u8 = 32;
const SGR_ON: [(u8, u8); 6] = [
    (BOLD, 1),
    (DIM, 2),
    (ITALIC, 3),
    (UNDERLINE, 4),
    (INVERSE, 7),
    (STRIKE, 9),
];

/// How to go from `previous` to `next`: whether to reset all, and the bits to turn on after.
///
/// Individual "attribute off" codes are avoided entirely: SGR 21 is "double underline" on
/// some terminals and "bold off" on others, and 22 clears bold and dim together, so any bit
/// going off resets everything and re-applies what should stay on.
fn attrs_change(previous: u8, next: u8) -> (bool, u8) {
    if previous & !next == 0 {
        (false, next & !previous)
    } else {
        (true, next)
    }
}

/// Appends SGR codes turning attribute bits on/off to move from `previous` to
/// `next`, returning `true` if it emitted SGR `0` (which also resets
/// colors — the caller must re-emit fg/bg after).
pub fn push_attrs(out: &mut Vec<String>, previous: u8, next: u8) -> bool {
    let (reset, on) = attrs_change(previous, next);
    if reset {
        out.push("0".to_string());
    }
    for (bit, code) in SGR_ON {
        if on & bit != 0 {
            out.push(code.to_string());
        }
    }
    reset
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::{DEFAULT_COLOR, INVERSE, UNDERLINE, push_attrs, push_bg, push_fg};

    #[test]
    fn default_color_pushes_the_reset_code() {
        let mut out = Vec::new();
        push_fg(&mut out, DEFAULT_COLOR);
        assert_eq!(
            out,
            vec!["39"],
            "the default foreground pushes the reset code 39"
        );
        let mut background = Vec::new();
        push_bg(&mut background, DEFAULT_COLOR);
        assert_eq!(
            background,
            vec!["49"],
            "the default background pushes the reset code 49"
        );
    }

    #[test]
    fn plain_colors_use_the_classic_codes() {
        let mut out = Vec::new();
        push_fg(&mut out, 1); // red
        assert_eq!(out, vec!["31"], "a plain color uses the classic code 31");
    }

    #[test]
    fn bright_colors_use_9x_and_10x() {
        let mut out = Vec::new();
        push_fg(&mut out, 9); // bright red: 30 + 60 + (9-8) = 91
        assert_eq!(out, vec!["91"], "a bright color uses code 91");
        let mut background = Vec::new();
        push_bg(&mut background, 9); // 40 + 60 + (9-8) = 101
        assert_eq!(background, vec!["101"], "a bright background uses code 101");
    }

    #[test]
    fn identical_attrs_emit_nothing() {
        let mut out = Vec::new();
        assert!(
            !push_attrs(&mut out, UNDERLINE, UNDERLINE),
            "identical attributes emit no change"
        );
        assert!(out.is_empty(), "identical attributes write nothing");
    }

    #[test]
    fn turning_a_bit_on_emits_only_that_code() {
        let mut out = Vec::new();
        assert!(
            !push_attrs(&mut out, 0, UNDERLINE),
            "no reset is needed to turn a bit on"
        );
        assert_eq!(out, vec!["4"], "turning a bit on writes code 4 alone");
    }

    #[test]
    fn turning_a_bit_off_resets_everything_and_reapplies_the_rest() {
        let mut out = Vec::new();
        let reset = push_attrs(&mut out, UNDERLINE | INVERSE, INVERSE);
        assert!(reset, "SGR has no code for only one bit off, so it resets");
        assert_eq!(
            out,
            vec!["0", "7"],
            "turning a bit off writes reset then the rest"
        ); // SGR 0, then re-apply inverse (7)
    }
}
