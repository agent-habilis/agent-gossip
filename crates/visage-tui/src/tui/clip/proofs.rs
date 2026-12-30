use crate::tui::clip::Clip;

fn any_clip() -> Clip {
    Clip {
        x: kani::any(),
        y: kani::any(),
        right: kani::any(),
        bottom: kani::any(),
    }
}

/// So a child never paints outside of any of its parents, also where the clips do not meet.
#[kani::proof]
fn a_cell_is_in_the_intersection_exactly_when_it_is_in_both() {
    let (one, two) = (any_clip(), any_clip());
    let (x, y): (i32, i32) = (kani::any(), kani::any());
    let both = one.contains(x, y) && two.contains(x, y);
    kani::cover!(both, "the clips meet");
    kani::cover!(one.contains(x, y) && !both, "a cell of one clip only");
    assert_eq!(
        one.intersect(two).contains(x, y),
        both,
        "a cell of only one of them shows, or a cell of both does not"
    );
}
