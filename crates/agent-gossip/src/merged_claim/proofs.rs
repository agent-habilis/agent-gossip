use crate::merged_claim::MergedClaim;

fn any_claim() -> MergedClaim<u8> {
    MergedClaim::of(kani::any(), kani::any(), kani::any(), kani::any())
}

#[kani::proof]
fn the_order_of_the_answers_does_not_matter() {
    let (one, two, three) = (any_claim(), any_claim(), any_claim());
    kani::cover!(one.is_ended() && !two.is_ended(), "one side saw the end");
    assert!(
        one.join(two) == two.join(one),
        "the screen would change with the faster peer"
    );
    assert!(
        one.join(two).join(three) == one.join(two.join(three)),
        "three answers would merge by their arrival"
    );
    assert!(one.join(one) == one, "an answer heard twice would count");
}

#[kani::proof]
fn an_end_wins_over_an_open_state() {
    let (one, two) = (any_claim(), any_claim());
    let both = one.join(two);
    kani::cover!(
        one.is_ended() && !one.is_by_worker() && two.is_by_worker() && !two.is_ended(),
        "the sender saw an end that the worker does not tell"
    );
    if one.is_ended() {
        assert!(both.is_ended(), "an ended task would be open again");
        assert!(!both.is_overdue(), "an ended task would be late");
    }
    if !one.is_ended() && !two.is_ended() && one.is_by_worker() {
        assert!(both.is_by_worker(), "the sender would speak for the worker");
    }
}
