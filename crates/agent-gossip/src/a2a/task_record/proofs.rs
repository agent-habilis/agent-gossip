use habilis_network::protocol::UnixSecs;

use crate::a2a::task_record::{ClockSkew, SKEW_FLOOR_SECS, skew_between};

/// For every pair of clocks, the end of time included, the verdict is the one that the distance
/// gives, and a host that is a minute off is never turned away for a clock that runs ahead.
#[kani::proof]
fn a_skew_is_judged_by_the_distance_of_the_clocks() {
    let sent: i64 = kani::any();
    let now: i64 = kani::any();
    let timeout: u64 = kani::any();
    let ahead = i128::from(sent) - i128::from(now);
    let skew = skew_between(UnixSecs::from_secs(sent), UnixSecs::from_secs(now), timeout);
    kani::cover!(skew == Some(ClockSkew::Behind), "a replay");
    kani::cover!(skew == Some(ClockSkew::Ahead), "a clock that runs ahead");
    kani::cover!(skew.is_none() && ahead < 0, "a normal delay");
    match skew {
        Some(ClockSkew::Behind) => assert!(-ahead > i128::from(timeout), "a live leg is refused"),
        Some(ClockSkew::Ahead) => assert!(
            ahead > i128::from(SKEW_FLOOR_SECS) && ahead > i128::from(timeout),
            "a healthy host is turned away"
        ),
        None => assert!(
            -ahead <= i128::from(timeout) && ahead <= i128::from(timeout.max(SKEW_FLOOR_SECS)),
            "a replay or a clock far ahead is taken for a live leg"
        ),
    }
}
