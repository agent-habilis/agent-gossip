use crate::tui::color::{DEFAULT_COLOR, attrs_change, code};

/// The terminal has exactly the attributes of the next cell, for every pair of cells.
#[kani::proof]
fn the_attributes_on_the_terminal_are_those_of_the_cell() {
    let (previous, next): (u8, u8) = (kani::any(), kani::any());
    let (reset, on) = attrs_change(previous, next);
    kani::cover!(reset && on != 0, "one goes off and another one stays");
    kani::cover!(!reset && on != 0, "one goes on");
    let kept = if reset { 0 } else { previous };
    assert_eq!(kept | on, next, "an attribute leaks into the next cell");
    assert!(
        previous != next || (!reset && on == 0),
        "the same look costs bytes"
    );
}

/// A code outside of these ranges is another command, such as blink.
#[kani::proof]
fn a_color_is_always_a_color_code() {
    let color: i32 = kani::any();
    kani::assume(color == DEFAULT_COLOR || (0..16).contains(&color));
    let foreground = code(color, 30);
    kani::cover!(foreground == 39, "the default");
    kani::cover!(foreground == 97, "the last bright color");
    assert!(
        matches!(foreground, 30..=37 | 39 | 90..=97),
        "SGR reads another range as a background or a style"
    );
    assert_eq!(code(color, 40), foreground + 10, "not the same background");
}
