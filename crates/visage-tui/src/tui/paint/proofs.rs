use crate::tui::clip::Clip;
use crate::tui::paint::{Canvas, Flow, ROOT_STYLE, screen_of};
use crate::tui::screen_buffer::ScreenBuffer;
use crate::view::Animation;

const WIDTH: i32 = 4;

/// Every row of wide (`W` and an empty cell) and narrow glyphs.
fn any_row() -> ScreenBuffer {
    let mut buffer = ScreenBuffer::new(WIDTH, 1);
    let mut is_second = false;
    for column in 0..3 {
        is_second = !is_second && kani::any();
        if is_second {
            buffer.chars[column] = "W".to_string();
            buffer.chars[column + 1] = String::new();
        }
    }
    buffer
}

fn any_clip() -> Clip {
    Clip {
        x: kani::any(),
        y: kani::any(),
        right: kani::any(),
        bottom: kani::any(),
    }
}

/// A half of a wide glyph moves all that comes after it in the row.
fn assert_no_half_glyph(buffer: &ScreenBuffer) {
    for column in 0..4 {
        let is_first = buffer.chars[column].as_bytes().first() == Some(&b'W');
        let has_second = column < 3 && buffer.chars[column + 1].is_empty();
        assert_eq!(is_first, has_second, "a half of a wide glyph");
    }
    assert!(!buffer.chars[0].is_empty(), "a row starts inside a glyph");
}

/// For any place and any clip, also far outside of the screen: no panic, and no half glyph.
#[kani::proof]
#[kani::unwind(6)]
fn a_glyph_over_any_row_leaves_no_half_glyph() {
    let mut buffer = any_row();
    let (x, y): (i32, i32) = (kani::any(), kani::any());
    let is_wide: bool = kani::any();
    let was_second = x == 2 && buffer.chars[2].is_empty();
    let (cluster, width) = if is_wide { ("W", 2) } else { ("n", 1) };
    let mut canvas = Canvas {
        buffer: &mut buffer,
        clip: any_clip(),
    };
    canvas.put((x, y), (cluster, width), ROOT_STYLE);
    kani::cover!(
        was_second && !buffer.chars[2].is_empty(),
        "the glyph covers the second half of another one"
    );
    kani::cover!(is_wide && x == 3 && y == 0, "a wide glyph at the edge");
    assert_no_half_glyph(&buffer);
}

// The one span of the row that can start and end inside a glyph. The sides are cut before the
// cells are set, so a longer box differs only in the cells between them. What the clip does is
// in the proof of `intersect`, for all values.
/// Over any row, a box leaves no half glyph at its sides.
#[kani::proof]
#[kani::unwind(6)]
fn a_box_over_any_row_leaves_no_half_glyph() {
    let mut buffer = any_row();
    let screen = screen_of(&buffer);
    let starts_inside = buffer.chars[1].is_empty();
    let ends_inside = buffer.chars[3].is_empty();
    let area = Clip {
        x: 1,
        y: 0,
        right: 3,
        bottom: 1,
    };
    let mut canvas = Canvas {
        buffer: &mut buffer,
        clip: screen,
    };
    canvas.fill(area, ROOT_STYLE);
    kani::cover!(starts_inside && ends_inside, "a glyph at each side");
    assert_no_half_glyph(&buffer);
}

/// A flow goes away from the start of the wire, one column for each step, and never jumps.
#[kani::proof]
fn an_animation_moves_one_column_for_each_step() {
    let animation = match kani::any::<u8>() % 3 {
        0 => Animation::Dots,
        1 => Animation::Dashes,
        _ => Animation::Pulse,
    };
    let (distance, clock): (i32, i32) = (kani::any(), kani::any());
    kani::assume((0..1 << 20).contains(&distance) && (0..i32::MAX).contains(&clock));
    let length = if kani::any() { 1 } else { 2 };
    let rest = if kani::any() { Flow::Dim } else { Flow::Still };
    let now = Flow::at(animation, (distance, length), clock, rest);
    let after = Flow::at(animation, (distance + 1, length), clock + 1, rest);
    kani::cover!(now == Flow::Dot, "a dot");
    kani::cover!(now == Flow::Dim, "between two of them, on a dim line");
    kani::cover!(now == Flow::Still, "the same, on another line");
    assert!(now == after, "the flow jumps");
}
