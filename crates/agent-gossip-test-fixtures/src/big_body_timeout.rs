use std::time::Duration;

/// Delivery budget for a **big (unlogged) multi-shard body**.
///
/// The engine keeps no log of a broadcast, so nothing sends a dropped shard again by itself. A
/// dropped shard is recovered only by the receiver's `shard/repair` ask, which waits until the
/// partial group gains nothing for `REASSEMBLY_ASK_IDLE`.
///
/// Asserting a big body's arrival within the steady-state `MSG_TIMEOUT` (1 min)
/// therefore asserts that **no shard is ever dropped** — which the design does
/// not promise; the repair path exists precisely because one can be. A budget
/// that cannot clear a full repair cycle turns a single lost shard into a test
/// failure, which is what made the multi-shard tests flaky. Adaptive like every
/// other wait here: a healthy run returns in well under a second, and only a
/// genuine stall pays the ceiling.
pub const BIG_BODY_TIMEOUT: Duration = Duration::from_mins(3);
