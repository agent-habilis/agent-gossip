use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use habilis_network::ops::{LONGEST_SEND_CALL, PendingSend, SendVerdict};
use habilis_network::protocol::{AuthorKey, ShardGroup};
use habilis_network::util::clock::Instant;

/// A shard that went to a peer is not sent to it again within this time: the next ask of a peer
/// leaves before the last burst is all there.
const RECENT: Duration = Duration::from_secs(2);

/// The sends in flight for 1 peer and group. A directed send takes about 2 round trips, so this
/// is how many shards go in that time, and QUIC paces the bytes.
const WINDOW: usize = 64;

/// How long 1 flight waits for its verdict. The bound of the engine is one of its parts and no
/// proof, so a flight ends here by itself, after that bound and a margin.
const FLIGHT_LIMIT: Duration = LONGEST_SEND_CALL.saturating_add(Duration::from_secs(10));

/// How many times 1 peer can get each shard of 1 group.
const COPIES_PER_PEER: u32 = 4;

/// The sends of 1 group that 1 peer can refuse, for each shard of it. A refused send is no copy,
/// but it costs a try, and a full inbox refuses many in a row.
const REFUSALS_PER_SHARD: u32 = 16;

/// The peer and group pairs that are served at once. With [`COPIES_PER_PEER`] and
/// [`REFUSALS_PER_SHARD`] this bounds what hostile peers can make this node do: for each pair, the
/// whole group taken 4 times and refused 16 times, only while the group is cached, and [`WINDOW`]
/// shards in flight. An ask of 1 pair more is refused.
const CAP: usize = 128;

/// What 1 peer still gets of 1 group.
struct Serve<F> {
    /// At most the 256 shards of the last ask.
    waiting: VecDeque<(u32, F)>,
    /// When each shard of the last [`RECENT`] went, without those that the peer refused.
    sent: HashMap<u32, Instant>,
    /// The sends that are in flight or that the peer took.
    copies: u32,
    refused: u32,
    /// The peer said that it has the group, and did not ask since. Its counts stay until another
    /// pair needs the place.
    done: bool,
    /// The shards on their way, at most [`WINDOW`]. The end of each asks for the next.
    flying: HashSet<u32>,
}

/// Whether the peer took the shard of 1 flight.
pub(crate) async fn taken(pending: PendingSend) -> bool {
    match n0_future::time::timeout(FLIGHT_LIMIT, pending).await {
        Ok(Ok(SendVerdict::Delivered | SendVerdict::Unconfirmed(_))) => true,
        Ok(Ok(SendVerdict::NotDelivered(_)) | Err(_)) | Err(_) => false,
    }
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
    /// `frames` with their shard indexes replace what waited for this peer and group, not what is
    /// on its way. Returns whether the caller has to send.
    pub(crate) fn ask(
        &mut self,
        asked: Asked<'_>,
        frames: impl IntoIterator<Item = (u32, F)>,
        now: Instant,
    ) -> bool {
        let Asked { peer, group, total } = asked;
        let key = (peer, group.clone());
        if !self.serves.contains_key(&key) && self.serves.len() >= CAP && !self.drop_done() {
            return false;
        }
        let serve = self.serves.entry(key).or_insert_with(|| Serve {
            waiting: VecDeque::new(),
            sent: HashMap::new(),
            copies: 0,
            refused: 0,
            done: false,
            flying: HashSet::new(),
        });
        serve.done = false;
        serve
            .sent
            .retain(|_, at| now.saturating_duration_since(*at) < RECENT);
        let refusals_left = serve.refused < total.saturating_mul(REFUSALS_PER_SHARD);
        let left = if refusals_left {
            let copies = total.saturating_mul(COPIES_PER_PEER);
            copies.saturating_sub(serve.copies)
        } else {
            0
        };
        let fresh = frames
            .into_iter()
            .filter(|(index, _)| !serve.sent.contains_key(index) && !serve.flying.contains(index));
        serve.waiting = fresh.take(left as usize).collect();
        serve.flying.len() < WINDOW && !serve.waiting.is_empty()
    }

    /// The next shard for `peer` with its index, which is now in flight. `None` when the window
    /// is full or nothing waits.
    pub(crate) fn next(
        &mut self,
        peer: AuthorKey,
        group: &ShardGroup,
        now: Instant,
    ) -> Option<(u32, F)> {
        let serve = self.serves.get_mut(&(peer, group.clone()))?;
        if serve.flying.len() >= WINDOW {
            return None;
        }
        let (index, frame) = serve.waiting.pop_front()?;
        serve.flying.insert(index);
        serve.sent.insert(index, now);
        serve.copies += 1;
        Some((index, frame))
    }

    /// The send of shard `index` ended. One that the peer did not take can be asked for at once,
    /// and counts as a refusal and not as a copy.
    pub(crate) fn ended(
        &mut self,
        peer: AuthorKey,
        group: &ShardGroup,
        (index, taken): (u32, bool),
    ) {
        if let Some(serve) = self.serves.get_mut(&(peer, group.clone()))
            && serve.flying.remove(&index)
            && !taken
        {
            serve.sent.remove(&index);
            serve.copies = serve.copies.saturating_sub(1);
            serve.refused = serve.refused.saturating_add(1);
        }
    }

    /// Nothing more goes to `peer` until it asks again: a send could not start, or it said that
    /// it has the group.
    pub(crate) fn stop(&mut self, peer: AuthorKey, group: &ShardGroup) {
        if let Some(serve) = self.serves.get_mut(&(peer, group.clone())) {
            serve.waiting.clear();
        }
    }

    /// `peer` has the group.
    pub(crate) fn complete(&mut self, peer: AuthorKey, group: &ShardGroup) {
        if let Some(serve) = self.serves.get_mut(&(peer, group.clone())) {
            serve.waiting.clear();
            serve.done = true;
        }
    }

    /// Make room for 1 pair. Returns whether it did.
    fn drop_done(&mut self) -> bool {
        let mut finished = self.serves.iter();
        let done = finished.find(|(_, serve)| serve.done && serve.flying.is_empty());
        let done: Option<(AuthorKey, ShardGroup)> = done.map(|(key, _)| key.clone());
        done.is_some_and(|key| self.serves.remove(&key).is_some())
    }

    /// Drop the senders of the groups that are no longer cached, and with them their counts.
    pub(crate) fn retain(&mut self, cached: impl Fn(&ShardGroup) -> bool) {
        self.serves.retain(|(_, group), _| cached(group));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use habilis_network::ops::LONGEST_SEND_CALL;
    use habilis_network::protocol::{AuthorKey, ShardGroup};
    use habilis_network::util::clock::Instant;
    use tokio::sync::oneshot;
    use tokio::time;

    use super::{
        Asked, CAP, COPIES_PER_PEER, RECENT, REFUSALS_PER_SHARD, ShardServes, WINDOW, taken,
    };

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
            total: TOTAL,
        };
        serves.ask(asked, frames(range), now)
    }

    const TOTAL: u32 = 200;

    fn next(serves: &mut ShardServes<u32>, now: Instant) -> Option<u32> {
        serves.next(peer(1), &group(), now).map(|(index, _)| index)
    }

    /// Send all that waits, each taken at once.
    fn drain(serves: &mut ShardServes<u32>, now: Instant) -> Vec<u32> {
        std::iter::from_fn(|| {
            let index = next(serves, now)?;
            serves.ended(peer(1), &group(), (index, true));
            Some(index)
        })
        .collect()
    }

    #[test]
    fn a_new_ask_replaces_what_waits_and_not_what_flies() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        assert!(
            ask(&mut serves, 1, 0..4, now),
            "an idle pair needs its caller to start it"
        );
        assert_eq!(next(&mut serves, now), Some(0), "the lowest goes first");
        ask(&mut serves, 1, 0..1, now);
        ask(&mut serves, 1, 7..9, now);

        assert_eq!(drain(&mut serves, now), [7, 8], "the old rest is gone");
    }

    #[test]
    fn a_window_of_shards_is_in_flight_and_no_more() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        ask(&mut serves, 1, 0..TOTAL, now);

        let flying = std::iter::from_fn(|| next(&mut serves, now)).count();
        assert_eq!(flying, WINDOW, "the bound of what is on its way");
        assert!(!ask(&mut serves, 1, 100..102, now), "no room to send");
        serves.ended(peer(1), &group(), (0, true));

        assert_eq!(next(&mut serves, now), Some(100), "1 ended, so 1 goes");
        assert_eq!(next(&mut serves, now), None, "the window is full again");
    }

    #[test]
    fn a_refused_shard_can_be_asked_for_at_once() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        ask(&mut serves, 1, 0..2, now);
        next(&mut serves, now);
        next(&mut serves, now);
        serves.ended(peer(1), &group(), (0, false));
        serves.ended(peer(1), &group(), (1, true));

        ask(&mut serves, 1, 0..2, now);

        assert_eq!(drain(&mut serves, now), [0], "only what it did not take");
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
            ask(&mut serves, 1, 0..TOTAL, now);
            sent += drain(&mut serves, now).len();
            now += RECENT;
        }
        assert_eq!(
            sent,
            (TOTAL * COPIES_PER_PEER) as usize,
            "the bound of 1 peer"
        );
    }

    #[test]
    fn a_refused_send_is_no_copy() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        for _ in 0..TOTAL * COPIES_PER_PEER {
            ask(&mut serves, 1, 0..1, now);
            next(&mut serves, now);
            serves.ended(peer(1), &group(), (0, false));
        }

        ask(&mut serves, 1, 0..1, now);
        assert_eq!(
            next(&mut serves, now),
            Some(0),
            "the peer has none of it yet"
        );
    }

    #[test]
    fn a_peer_that_refuses_every_send_is_given_up() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        let mut tried = 0;
        for _ in 0..TOTAL * REFUSALS_PER_SHARD * 2 {
            ask(&mut serves, 1, 0..1, now);
            if next(&mut serves, now).is_some() {
                tried += 1;
                serves.ended(peer(1), &group(), (0, false));
            }
        }

        assert_eq!(tried, TOTAL * REFUSALS_PER_SHARD, "work has an end");
    }

    #[test]
    fn pairs_that_have_the_group_make_room_for_new_ones() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        for byte in 0..u8::try_from(CAP).expect("the cap fits a byte") {
            ask(&mut serves, byte, 0..1, now);
            serves.complete(peer(byte), &group());
        }

        assert!(
            ask(&mut serves, u8::MAX, 0..1, now),
            "a finished pair holds no place"
        );
    }

    #[test]
    fn a_complete_keeps_the_count_of_copies() {
        let mut serves = ShardServes::default();
        let mut now = Instant::now();
        let mut sent = 0;
        for _ in 0..COPIES_PER_PEER * 10 {
            ask(&mut serves, 1, 0..TOTAL, now);
            sent += drain(&mut serves, now).len();
            serves.complete(peer(1), &group());
            now += RECENT;
        }

        assert_eq!(
            sent,
            (TOTAL * COPIES_PER_PEER) as usize,
            "saying complete buys nothing"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_flight_with_no_verdict_gives_its_place_back() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        ask(&mut serves, 1, 0..TOTAL, now);
        while next(&mut serves, now).is_some() {}
        // The peer goes silent: the engine holds its end and says nothing.
        let (_silent, pending) = oneshot::channel();

        let ended = time::timeout(LONGEST_SEND_CALL * 3, taken(pending)).await;

        let was_taken = ended.expect("each flight ends by itself");
        serves.ended(peer(1), &group(), (0, was_taken));
        assert!(next(&mut serves, now).is_some(), "the window has room");
    }

    #[test]
    fn a_stopped_sender_starts_again_with_the_next_ask() {
        let mut serves = ShardServes::default();
        let now = Instant::now();
        ask(&mut serves, 1, 0..4, now);
        next(&mut serves, now);
        serves.stop(peer(1), &group());
        assert_eq!(next(&mut serves, now), None, "nothing waits");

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
