use crate::tui::diff::Span;

const WIDTH: i32 = 6;

/// The terminal shows the new row after it: each cell that changed is written or erased, no
/// text is erased, and no write starts or stops inside a wide glyph.
#[kani::proof]
#[kani::unwind(8)]
fn a_span_covers_every_change_and_erases_only_blanks() {
    let (changes, seconds, blanks): (u8, u8, u8) = (kani::any(), kani::any(), kani::any());
    let bit = |mask: u8, column: i32| mask & (1 << column) != 0;
    // The second cell of a glyph has a first one before it, which is not blank.
    kani::assume(!bit(seconds, 0) && seconds & (seconds << 1) == 0);
    kani::assume(blanks & (seconds | (seconds >> 1)) == 0);
    let span = Span::of(
        WIDTH,
        |column| bit(changes, column),
        |column| bit(seconds, column),
        |column| bit(blanks, column),
    );
    let column: i32 = kani::any();
    kani::assume((0..WIDTH).contains(&column));
    let Some(Span { left, end, erase }) = span else {
        assert!(!bit(changes, column), "a change that no byte carries");
        return;
    };
    kani::cover!(erase && left < end, "text and then an erase");
    kani::cover!(
        bit(seconds, left + 1) && !bit(changes, left),
        "a glyph pulls the start"
    );
    assert!(0 <= left && left <= end && end <= WIDTH, "out of the row");
    let written = left <= column && column < end;
    let erased = erase && column >= end;
    assert!(
        !bit(changes, column) || written || erased,
        "an old cell stays on the screen"
    );
    assert!(!erased || bit(blanks, column), "an erase removes text");
    assert!(!bit(seconds, left), "a write starts inside a glyph");
    assert!(
        end == WIDTH || !bit(seconds, end),
        "a write stops inside a glyph"
    );
}
