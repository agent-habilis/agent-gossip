use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use habilis_network::protocol::{AuthorKey, ShardGroup};
use habilis_network::util::clock::Instant;

/// A shard that went to a peer is not sent to it again within this time: the next ask of a peer
/// leaves before the last burst is all there.
const RECENT: Duration = Duration::from_secs(2);

/// How many times 1 peer can get each shard of 1 group.
const COPIES_PER_PEER: u32 = 4;

/// The peer and group pairs that are served at once. With [`COPIES_PER_PEER`] this is the most
/// that hostile peers can make this node send: each pair, the whole group 4 times, only while the
/// group is cached, and 1 shard in flight per pair. An ask of 1 pair more is refused.
const CAP: usize = 128;

/// What 1 peer still gets of 1 group.
struct Serve<F> {
    /// At most the 256 shards of the last ask.
    waiting: VecDeque<(u32, F)>,
    /// When each shard of the last [`RECENT`] went.
    sent: HashMap<u32, Instant>,
    total_sent: u32,
    /// 1 shard is on its way, and its end asks for the next.
    in_flight: bool,
}

/// Who asked, and for which group of how many shards.
#[derive(Clone, Copy)]
pub(crate) struct Asked<'caller> {
    pub(crate) peer: AuthorKey,
    pub(crate) group: &'caller ShardGroup,
    pub(crate) total: u32,
}

/// The paced senders of the cached groups: 1 for each peer and group that asked.
pub(crate) struct ShardServes<F> {
    serves: HashMap<(AuthorKey, ShardGroup), Serve<F>>,
}

impl<F> Default for ShardServes<F> {
    fn default() -> Self {
        Self {
            serves: HashMap::new(),
        }
    }
}

impl<F> ShardServes<F> {
    /// `frames` with their shard indexes replace what waited for this peer and group. Returns
    /// whether the caller has to start the sender.
    pub(crate) fn ask(
        &mut self,
        asked: Asked<'_>,
        frames: impl IntoIterator<Item = (u32, F)>,
        now: Instant,
    ) -> bool {
        let Asked { peer, group, total } = asked;
        let key = (peer, group.clone());
        if !self.serves.contains_key(&key) && self.serves.len() >= CAP {
            return false;
        }
        let serve = self.serves.entry(key).or_insert_with(|| Serve {
            waiting: VecDeque::new(),
            sent: HashMap::new(),
            total_sent: 0,
            in_flight: false,
        });
        serve
            .sent
            .retain(|_, at| now.saturating_duration_since(*at) < RECENT);
        let left = total
            .saturating_mul(COPIES_PER_PEER)
            .saturating_sub(serve.total_sent);
        let fresh = frames
            .into_iter()
            .filter(|(index, _)| !serve.sent.contains_key(index));
        serve.waiting = fresh.take(left as usize).collect();
        !serve.in_flight && !serve.waiting.is_empty()
    }

    /// The next shard for `peer`, which is now in flight. `None` leaves the sender stopped.
    pub(crate) fn next(&mut self, peer: AuthorKey, group: &ShardGroup, now: Instant) -> Option<F> {
        let serve = self.serves.get_mut(&(peer, group.clone()))?;
        let next = serve.waiting.pop_front();
        serve.in_flight = next.is_some();
        let (index, frame) = next?;
        serve.sent.insert(index, now);
        serve.total_sent += 1;
        Some(frame)
    }

    /// Nothing more goes to `peer` until it asks again: a send could not start, or it said that
    /// it has the group.
    pub(crate) fn stop(&mut self, peer: AuthorKey, group: &ShardGroup) {
        if let Some(serve) = self.serves.get_mut(&(peer, group.clone())) {
            serve.waiting.clear();
            serve.in_flight = false;
        }
    }

    /// Drop the senders of the groups that are no longer cached, and with them their counts.
    pub(crate) fn retain(&mut self, cached: impl Fn(&ShardGroup) -> bool) {
        self.serves.retain(|(_, group), _| cached(group));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use habilis_network::protocol::{AuthorKey, ShardGroup};
    use habilis_network::util::clock::Instant;

    use super::{Asked, CAP, COPIES_PER_PEER, RECENT, ShardServes};

    fn peer(byte: u8) -> AuthorKey {
        AuthorKey::from([byte; 32])
    }

    fn group() -> ShardGroup {
        ShardGroup::parse_uuid("550e8400-e29b-41d4-a716-446655440000")
            .expect("the constant has the form of a group")
    }

    fn frames(range: std::ops::Range<u32>) -> impl Iterator<Item = (u32, u32)> {
        range.map(|index| (index, index))
    }

    fn ask(
        serves: &mut ShardServes<u32>,
        byte: u8,
        range: std::ops::Range<u32>,
        now: Instant,
    ) -> bool {
        let group = group();
        let asked = Asked {
            peer: peer(byte),
            group: &group,
            total: 10,
        };
        serves.ask(asked, frames(range), now)
    }

    fn drain(serves: &mut ShardServes<u32>, now: Instant) -> Vec<u32> {
        std::iter::from_fn(|| serves.next(peer(1), &group(), now)).collect()
    }

    #[test]
    fn one_sender_runs_and_a_new_ask_replaces_the_rest() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        assert!(
            ask(&mut serves, 1, 0..4, now),
            "an idle pair needs its caller to start it"
        );
        assert_eq!(
            serves.next(peer(1), &group(), now),
            Some(0),
            "the lowest shard of the ask goes first"
        );
        assert!(
            !ask(&mut serves, 1, 7..9, now),
            "a second sender would break the pace"
        );

        assert_eq!(drain(&mut serves, now), [7, 8], "the old rest is gone");
    }

    #[test]
    fn a_shard_sent_a_moment_ago_is_not_sent_again() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        ask(&mut serves, 1, 0..3, now);
        drain(&mut serves, now);

        ask(&mut serves, 1, 0..5, now);
        assert_eq!(drain(&mut serves, now), [3, 4], "only what did not go");

        let later = now + RECENT + Duration::from_millis(1);
        ask(&mut serves, 1, 0..2, later);
        assert_eq!(drain(&mut serves, later), [0, 1], "it was lost on the way");
    }

    #[test]
    fn a_peer_gets_a_group_a_few_times_and_no_more() {
        let mut serves = ShardServes::default();
        let mut now = Instant::now();
        let mut sent = 0;
        for _ in 0..COPIES_PER_PEER * 10 {
            ask(&mut serves, 1, 0..10, now);
            sent += drain(&mut serves, now).len();
            now += RECENT;
        }
        assert_eq!(sent, 10 * COPIES_PER_PEER as usize, "the bound of 1 peer");
    }

    #[test]
    fn a_stopped_sender_starts_again_with_the_next_ask() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        ask(&mut serves, 1, 0..4, now);
        serves.next(peer(1), &group(), now);
        serves.stop(peer(1), &group());
        assert_eq!(
            serves.next(peer(1), &group(), now),
            None,
            "the next ask restarts it, nothing else"
        );

        assert!(ask(&mut serves, 1, 2..4, now), "the caller starts it");
    }

    #[test]
    fn the_senders_are_capped_and_end_with_their_group() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        let started = (0..=u8::MAX)
            .filter(|byte| ask(&mut serves, *byte, 0..4, now))
            .count();
        assert_eq!(started, CAP, "no sender past the cap");

        serves.retain(|_| false);
        assert!(
            ask(&mut serves, 250, 0..4, now),
            "a group that left the cache must not hold a place"
        );
    }
}
