use std::collections::HashMap;
use std::time::Duration;

use habilis_network::protocol::{AuthorKey, Nickname};
use habilis_network::util::consts::REASSEMBLY_MAX_GROUP_LIFETIME;
use n0_future::time::Instant;

/// A peer that gained no shard for this long is named as not reached.
pub(crate) const NO_PROGRESS: Duration = Duration::from_secs(10);

/// The longest that 1 body settles. Until then a peer is waited for as long as it gains; a
/// receiver drops the group at this age anyway.
pub(crate) const LONGEST: Duration = REASSEMBLY_MAX_GROUP_LIFETIME;

/// What the queue does with a body that settles.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Wait,
    /// Each owed peer has the body, left, or is named.
    Answer,
    /// Every owed peer left and nobody has the body, so it goes to the members that are there now.
    StartOver,
}

struct Owed {
    nickname: Nickname,
    held: u32,
    moved: Instant,
}

/// The peers that a split body still has to reach, from its last shard on. It holds no more than
/// the members that were live then.
pub(crate) struct Settling {
    owed: HashMap<AuthorKey, Owed>,
    not_reached: Vec<Nickname>,
    since: Instant,
    /// Whether a peer said that it has the body.
    taken: bool,
}

impl Settling {
    pub(crate) fn new(live: impl IntoIterator<Item = (AuthorKey, Nickname)>, now: Instant) -> Self {
        let owed = live.into_iter().map(|(key, nickname)| {
            let owed = Owed {
                nickname,
                held: 0,
                moved: now,
            };
            (key, owed)
        });
        Self {
            owed: owed.collect(),
            not_reached: Vec::new(),
            since: now,
            taken: false,
        }
    }

    /// What `peer` says it holds. A peer that is not owed the body changes nothing.
    pub(crate) fn heard(&mut self, peer: &AuthorKey, (held, complete): (u32, bool), now: Instant) {
        if complete {
            self.taken |= self.owed.remove(peer).is_some();
        } else if let Some(owed) = self.owed.get_mut(peer)
            && held > owed.held
        {
            owed.held = held;
            owed.moved = now;
        }
    }

    pub(crate) fn left(&mut self, peer: &AuthorKey) {
        self.owed.remove(peer);
    }

    /// Name each peer that stopped to gain.
    pub(crate) fn expire(&mut self, now: Instant) {
        let too_long = now.saturating_duration_since(self.since) >= LONGEST;
        let stopped = self.owed.extract_if(|_, owed| {
            too_long || now.saturating_duration_since(owed.moved) >= NO_PROGRESS
        });
        self.not_reached
            .extend(stopped.map(|(_, owed)| owed.nickname));
    }

    /// With no member, a body that nobody has stays: a link can still count as up after the last
    /// member left, so a send could reach nobody.
    pub(crate) fn verdict(&self, member_is_live: bool) -> Verdict {
        if !self.owed.is_empty() {
            Verdict::Wait
        } else if self.has_news() {
            Verdict::Answer
        } else if member_is_live {
            Verdict::StartOver
        } else {
            Verdict::Wait
        }
    }

    /// Whether any peer has the body, or was named. Without one, every owed peer left.
    pub(crate) fn has_news(&self) -> bool {
        self.taken || !self.not_reached.is_empty()
    }

    pub(crate) fn into_not_reached(self) -> Vec<Nickname> {
        self.not_reached
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::{AuthorKey, Nickname};
    use n0_future::time::Instant;

    use super::{LONGEST, NO_PROGRESS, Settling, Verdict};

    fn key(byte: u8) -> AuthorKey {
        AuthorKey::from([byte; 32])
    }

    fn owed_to(names: &[&str], now: Instant) -> Settling {
        let live = (1..).zip(names);
        Settling::new(
            live.map(|(byte, name)| (key(byte), Nickname::from(*name))),
            now,
        )
    }

    #[test]
    fn it_settles_when_every_peer_has_the_body() {
        let now = Instant::now();
        let mut settling = owed_to(&["one", "two"], now);

        settling.heard(&key(1), (8, true), now);
        assert_eq!(
            settling.verdict(true),
            Verdict::Wait,
            "the second is still owed"
        );
        settling.heard(&key(2), (8, true), now);

        assert_eq!(settling.verdict(false), Verdict::Answer, "nobody is left");
        assert!(settling.into_not_reached().is_empty(), "nobody is named");
    }

    #[test]
    fn a_peer_that_gains_nothing_is_named_and_one_that_gains_is_waited_for() {
        let now = Instant::now();
        let mut settling = owed_to(&["frozen", "slow"], now);
        let half = NO_PROGRESS / 2;

        settling.heard(&key(2), (3, false), now + half);
        settling.expire(now + NO_PROGRESS);
        assert_eq!(settling.verdict(true), Verdict::Wait, "the slow one gained");
        settling.heard(&key(2), (3, false), now + NO_PROGRESS);
        settling.expire(now + half + NO_PROGRESS);

        assert_eq!(
            settling.verdict(true),
            Verdict::Answer,
            "the same count twice is no gain"
        );
        let mut named = settling.into_not_reached();
        named.sort_by(|one, other| one.as_str().cmp(other.as_str()));
        assert_eq!(
            named,
            [Nickname::from("frozen"), Nickname::from("slow")],
            "both stopped in the end"
        );
    }

    #[test]
    fn a_peer_that_leaves_is_not_named_and_a_stranger_changes_nothing() {
        let now = Instant::now();
        let mut settling = owed_to(&["one"], now);

        settling.heard(&key(9), (8, true), now);
        assert_eq!(
            settling.verdict(true),
            Verdict::Wait,
            "a later joiner is owed nothing"
        );
        assert!(!settling.has_news(), "so its complete is no news");
        settling.left(&key(1));

        assert_eq!(
            settling.verdict(true),
            Verdict::StartOver,
            "a leaver took nothing with it, so a member that is there needs the body"
        );
        assert_eq!(
            settling.verdict(false),
            Verdict::Wait,
            "with no member it waits for one"
        );
    }

    #[test]
    fn a_body_that_1_peer_has_is_answered_when_the_others_leave() {
        let now = Instant::now();
        let mut settling = owed_to(&["one", "two"], now);

        settling.heard(&key(1), (8, true), now);
        settling.left(&key(2));

        assert_eq!(settling.verdict(false), Verdict::Answer, "one has it");
    }

    #[test]
    fn a_trickle_does_not_hold_the_next_broadcast_for_ever() {
        let now = Instant::now();
        let mut settling = owed_to(&["trickle"], now);
        let step = NO_PROGRESS / 2;
        let mut at = now;
        let mut held = 0;
        while at < now + LONGEST {
            at += step;
            held += 1;
            settling.heard(&key(1), (held, false), at);
            settling.expire(at);
        }

        assert_eq!(
            settling.verdict(true),
            Verdict::Answer,
            "the longest wait ended it, and it is named"
        );
    }
}
