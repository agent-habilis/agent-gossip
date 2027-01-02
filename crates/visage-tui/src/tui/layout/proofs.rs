use crate::tui::layout::{share, space_before};
use crate::view::JustifyContent;

const CHILDREN: usize = 3;

/// Small numbers, as CBMC is slow with a division: the code has no case that depends on
/// how large they are.
fn any_line(largest: u8, steepest: u8) -> ([i32; CHILDREN], [u16; CHILDREN]) {
    let sizes: [u8; CHILDREN] = kani::any();
    let factors: [u8; CHILDREN] = kani::any();
    kani::assume(sizes.iter().all(|size| *size <= largest));
    kani::assume(factors.iter().all(|factor| *factor <= steepest));
    (sizes.map(i32::from), factors.map(u16::from))
}

/// The children fill the line, with no cell too many or too few.
#[kani::proof]
#[kani::unwind(5)]
fn grow_gives_every_free_cell() {
    let (before, factors) = any_line(7, 3);
    let free = i32::from(kani::any::<u8>() % 16);
    let mut sizes = before;
    share(&mut sizes, &factors, free);
    let grows = factors.iter().any(|factor| *factor > 0);
    kani::cover!(grows && free % 3 == 1, "the division leaves a rest");
    let given: i32 = sizes.iter().sum::<i32>() - before.iter().sum::<i32>();
    assert_eq!(given, if grows { free } else { 0 }, "a gap at the end");
    for child in 0..CHILDREN {
        assert!(sizes[child] >= before[child], "a child got smaller");
        assert!(
            factors[child] > 0 || sizes[child] == before[child],
            "a child with no factor grew"
        );
    }
}

/// The line loses all the missing cells, or all that its children can give.
#[kani::proof]
#[kani::unwind(6)]
fn shrink_takes_the_missing_cells_and_no_size_is_negative() {
    let (before, factors) = any_line(3, 2);
    let missing = i32::from(kani::any::<u8>() % 11);
    let mut sizes = before;
    share(&mut sizes, &factors, -missing);
    let pairs = before.iter().zip(&factors);
    let can_give: i32 = pairs
        .filter(|(_, factor)| **factor > 0)
        .map(|(size, _)| size)
        .sum();
    kani::cover!(missing > can_give, "the line is too long at any size");
    kani::cover!(
        missing < can_give && sizes[0] == 0 && before[0] > 0,
        "a child is at 0 and the others go on"
    );
    let taken = before.iter().sum::<i32>() - sizes.iter().sum::<i32>();
    assert_eq!(taken, missing.min(can_give), "the line leaves its box");
    for child in 0..CHILDREN {
        assert!(sizes[child] >= 0, "a size below 0");
        assert!(sizes[child] <= before[child], "a child got larger");
        assert!(
            factors[child] > 0 || sizes[child] == before[child],
            "a child with no factor shrank"
        );
    }
}

/// The children stay in their order and in the line.
#[kani::proof]
fn justify_keeps_the_order_and_the_box() {
    let justify = match kani::any::<u8>() % 6 {
        0 => JustifyContent::FlexStart,
        1 => JustifyContent::Center,
        2 => JustifyContent::FlexEnd,
        3 => JustifyContent::SpaceBetween,
        4 => JustifyContent::SpaceAround,
        _ => JustifyContent::SpaceEvenly,
    };
    let free = i32::from(kani::any::<u8>() % 32);
    let count = usize::from(kani::any::<u8>() % 4) + 1;
    let index = usize::from(kani::any::<u8>()) % count;
    let space = space_before(justify, free, index, count);
    kani::cover!(space > 0 && space < free, "a child between the ends");
    assert!((0..=free).contains(&space), "a child leaves the line");
    if index + 1 < count {
        assert!(
            space <= space_before(justify, free, index + 1, count),
            "the next child would cover this one"
        );
    }
}
