use std::collections::HashMap;
use std::time::{Duration, Instant};

use habilis_network::protocol::AuthorKey;

/// The window of one count.
const WINDOW: Duration = Duration::from_secs(5);

/// What one kind of ask may cost in one window.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) per_member: u32,
    /// The table of members holds at most this many keys, because a key enters it only with an
    /// ask that this cap admits, and it is cleared with each window.
    pub(crate) global: u32,
}

/// One small ask makes this node send the cached frames of a whole group again.
pub(crate) const REPAIR_LIMITS: Limits = Limits {
    per_member: 8,
    global: 32,
};

/// An observer asks each peer once in a round, and a round starts at most once in a window. The
/// global cap serves many screens on one gossip.
pub(crate) const TELEMETRY_LIMITS: Limits = Limits {
    per_member: 2,
    global: 32,
};

/// How many asks of one kind this node serves, so that a member cannot take the whole service.
pub(crate) struct AskBudget {
    limits: Limits,
    window_start: Instant,
    total: u32,
    per_member: HashMap<AuthorKey, u32>,
}

impl AskBudget {
    pub(crate) fn new(limits: Limits, now: Instant) -> Self {
        Self {
            limits,
            window_start: now,
            total: 0,
            per_member: HashMap::new(),
        }
    }

    /// Whether the ask of `member` at `now` is served. An ask that is served counts.
    pub(crate) fn admit(&mut self, member: AuthorKey, now: Instant) -> bool {
        if now.saturating_duration_since(self.window_start) >= WINDOW {
            self.window_start = now;
            self.total = 0;
            self.per_member.clear();
        }
        if self.total >= self.limits.global {
            return false;
        }
        let asked = self.per_member.entry(member).or_insert(0);
        if *asked >= self.limits.per_member {
            return false;
        }
        *asked += 1;
        self.total += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use habilis_network::protocol::AuthorKey;

    use super::{AskBudget, REPAIR_LIMITS, TELEMETRY_LIMITS, WINDOW};

    fn member(byte: u8) -> AuthorKey {
        AuthorKey::from([byte; 32])
    }

    #[test]
    fn one_member_gets_its_share_and_no_more_in_one_window() {
        let now = Instant::now();
        let mut budget = AskBudget::new(REPAIR_LIMITS, now);
        let served = (0..REPAIR_LIMITS.per_member * 10)
            .filter(|_| budget.admit(member(1), now))
            .count();
        assert_eq!(
            served, REPAIR_LIMITS.per_member as usize,
            "10 times the share of one member serves exactly the share"
        );
    }

    #[test]
    fn all_members_together_get_the_global_cap_and_no_more() {
        let now = Instant::now();
        let mut budget = AskBudget::new(REPAIR_LIMITS, now);
        let asks = (0..=255u8).flat_map(|byte| (0..REPAIR_LIMITS.per_member).map(move |_| byte));
        let served = asks.filter(|byte| budget.admit(member(*byte), now)).count();
        assert_eq!(
            served, REPAIR_LIMITS.global as usize,
            "256 members that ask at the cap are served the global cap"
        );
        assert!(
            budget.per_member.len() <= REPAIR_LIMITS.global as usize,
            "the table of members never holds more keys than the global cap"
        );
    }

    #[test]
    fn a_new_window_serves_a_member_again_and_clears_the_table() {
        let now = Instant::now();
        let mut budget = AskBudget::new(REPAIR_LIMITS, now);
        for _ in 0..REPAIR_LIMITS.per_member {
            assert!(budget.admit(member(1), now), "the share is served");
        }
        assert!(!budget.admit(member(1), now), "the next ask is refused");
        let later = now + WINDOW + Duration::from_millis(1);
        assert!(
            budget.admit(member(1), later),
            "the member is served again in the next window"
        );
        assert_eq!(
            budget.per_member.len(),
            1,
            "the table holds only the member of the new window"
        );
    }

    #[test]
    fn a_screen_that_asks_too_often_is_refused() {
        let now = Instant::now();
        let mut budget = AskBudget::new(TELEMETRY_LIMITS, now);
        let served = (0..TELEMETRY_LIMITS.per_member * 10)
            .filter(|_| budget.admit(member(1), now))
            .count();
        assert_eq!(
            served, TELEMETRY_LIMITS.per_member as usize,
            "10 times the share of one screen serves exactly the share"
        );
    }
}
