use std::collections::VecDeque;
use std::time::Duration;

use habilis_network::protocol::reassembly::RepairTicket;
use habilis_network::util::clock::Instant;
use habilis_network::util::consts::REASSEMBLY_STALE;

/// How long a "complete" that could not start is tried again. The author names this node, or
/// its shards keep coming and the engine says "complete" again.
const COMPLETE_FOR: Duration = Duration::from_secs(30);

/// The groups whose ask can wait at once. One more drops the oldest.
const CAP: usize = 32;

/// An ask that fails for this long is worth a warning: the card of the author is on its way for a
/// moment only.
const WARN_AFTER: Duration = Duration::from_secs(10);

struct Unsent {
    ticket: RepairTicket,
    since: Instant,
    warned: bool,
}

/// The asks and "complete"s that could not start, at most 1 for each author and group. Without
/// this the next try is the next ask of the engine, which waits up to a minute, and a "complete"
/// is asked for once.
#[derive(Default)]
pub(crate) struct UnsentAsks {
    asks: VecDeque<Unsent>,
}

impl UnsentAsks {
    /// `ticket` could not be sent. A newer ticket of its group takes its place. Returns whether
    /// to warn, which is 1 time for a group.
    pub(crate) fn failed(&mut self, ticket: RepairTicket, now: Instant) -> bool {
        let held = self.position(&ticket);
        let held = held.and_then(|at| self.asks.remove(at));
        let (since, mut warned) = held.map_or((now, false), |held| (held.since, held.warned));
        let warn = !warned && now.saturating_duration_since(since) >= WARN_AFTER;
        warned |= warn;
        if self.asks.len() >= CAP {
            self.asks.pop_front();
        }
        self.asks.push_back(Unsent {
            ticket,
            since,
            warned,
        });
        warn
    }

    /// An ask of the group of `ticket` went out, so none of it waits.
    pub(crate) fn sent(&mut self, ticket: &RepairTicket) {
        if let Some(at) = self.position(ticket) {
            self.asks.remove(at);
        }
    }

    /// What to try now. Each stays until [`Self::sent`], or until it is too old to matter: a
    /// receiver drops a group that gained nothing for [`REASSEMBLY_STALE`].
    pub(crate) fn due(&mut self, now: Instant) -> Vec<RepairTicket> {
        self.asks.retain(|unsent| {
            let keep = if unsent.ticket.is_complete() {
                COMPLETE_FOR
            } else {
                REASSEMBLY_STALE
            };
            now.saturating_duration_since(unsent.since) < keep
        });
        self.asks
            .iter()
            .map(|unsent| unsent.ticket.clone())
            .collect()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.asks.is_empty()
    }

    fn position(&self, ticket: &RepairTicket) -> Option<usize> {
        self.asks.iter().position(|unsent| {
            unsent.ticket.author == ticket.author && unsent.ticket.group == ticket.group
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use habilis_network::protocol::messages::{AppFrameParams, Message};
    use habilis_network::protocol::reassembly::{ReassemblyStore, RepairTicket};
    use habilis_network::protocol::{Identity, MeshId, MessageBody, Nickname, Shard, ShardGroup};
    use habilis_network::util::clock::Instant;
    use habilis_network::util::consts::{REASSEMBLY_ASK_IDLE, REASSEMBLY_STALE};

    use super::{CAP, COMPLETE_FOR, UnsentAsks, WARN_AFTER};
    use crate::a2a::wire;

    /// What the engine asks for when `held` of 8 shards of `author` came.
    fn ticket(author: &Identity, held: u32) -> RepairTicket {
        let group = ShardGroup::parse_uuid("550e8400-e29b-41d4-a716-446655440000")
            .expect("the constant has the form of a group");
        let mut store = ReassemblyStore::default();
        let now = Instant::now();
        for index in 0..held {
            let mut message = Message::new_app(
                &MeshId::from("mesh"),
                &Nickname::from("author"),
                AppFrameParams::new(
                    wire::app_tag(wire::REQ),
                    None,
                    None,
                    MessageBody::try_new("x").expect("a legal body"),
                ),
            );
            message.shard = Some(Shard::new(group.clone(), 8).index(index));
            store.ingest(&message.sign(author), now);
        }
        let mut tickets = store.take_asks(now + REASSEMBLY_ASK_IDLE);
        tickets
            .next()
            .expect("an ask is due, or the group is complete")
    }

    #[test]
    fn an_ask_with_no_card_goes_out_at_the_first_try_after_the_card_came() {
        let mut asks = UnsentAsks::default();
        let now = Instant::now();
        let author = Identity::generate();
        asks.failed(ticket(&author, 3), now);
        let second = now + Duration::from_secs(1);
        assert_eq!(
            asks.due(second).len(),
            1,
            "tried again while there is no card"
        );
        asks.failed(ticket(&author, 3), second);

        let due = asks.due(now + Duration::from_secs(2));
        assert_eq!(
            due.len(),
            1,
            "this one can be sealed, so it leaves the list"
        );
        asks.sent(&due[0]);

        assert!(asks.is_empty(), "nothing is tried twice");
    }

    #[test]
    fn a_newer_ask_of_a_group_takes_the_place_of_the_older_one() {
        let mut asks = UnsentAsks::default();
        let now = Instant::now();
        let author = Identity::generate();
        asks.failed(ticket(&author, 3), now);
        asks.failed(ticket(&author, 5), now);

        let due = asks.due(now);

        assert_eq!(due.len(), 1, "1 for each author and group");
        assert_eq!(due[0].held, 5, "it says what is held now");
    }

    #[test]
    fn an_ask_that_keeps_failing_warns_one_time() {
        let mut asks = UnsentAsks::default();
        let now = Instant::now();
        let held = ticket(&Identity::generate(), 3);
        assert!(!asks.failed(held.clone(), now), "a card can be on its way");
        let later = now + WARN_AFTER;
        assert!(asks.failed(held.clone(), later), "it is not coming soon");
        assert!(!asks.failed(held, later), "said once");
    }

    #[test]
    fn each_is_given_up_when_it_is_too_old_to_matter() {
        let mut asks = UnsentAsks::default();
        let now = Instant::now();
        asks.failed(ticket(&Identity::generate(), 3), now);
        asks.failed(ticket(&Identity::generate(), 8), now);

        assert_eq!(asks.due(now + COMPLETE_FOR).len(), 1, "the complete one");
        assert!(asks.due(now + REASSEMBLY_STALE).is_empty(), "both");
    }

    #[test]
    fn the_waiting_asks_are_capped() {
        let mut asks = UnsentAsks::default();
        let now = Instant::now();
        for _ in 0..CAP * 10 {
            asks.failed(ticket(&Identity::generate(), 3), now);
        }

        assert_eq!(asks.due(now).len(), CAP, "the oldest went");
    }
}
