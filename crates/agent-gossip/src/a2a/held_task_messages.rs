use std::collections::{HashMap, VecDeque};

use habilis_network::protocol::AuthorKey;
use tokio::time::Instant;

use crate::a2a::surfaced_event::{SurfacedEvent, task_sender};
use crate::a2a::tuning;

/// The inbound task messages that the event ring dropped, oldest first. It holds at most
/// [`tuning::HELD_TASK_MESSAGES_CAP`] of them and `byte_cap` bytes, each for
/// [`tuning::HELD_TASK_MESSAGE_TTL`].
///
/// A new message is refused when it does not fit the byte cap, or the
/// [`tuning::HELD_SENDER_BYTES_CAP`] of its sender. The first message of the queue, and of each
/// sender, fits whatever its size. So 4 senders with 16 MiB each fill 64 MiB, and a later message
/// is refused until one expires.
///
/// Past the count cap, the sender that holds the most messages loses its newest one, so a flood
/// can remove a message that is held. A sender keeps 1 while the senders that hold a message are
/// fewer than the count cap.
pub(crate) struct HeldTaskMessages {
    byte_cap: usize,
    bytes: usize,
    entries: VecDeque<Entry>,
}

struct Entry {
    bytes: usize,
    held_at: Instant,
    event: SurfacedEvent,
}

impl Entry {
    fn is_live(&self, now: Instant) -> bool {
        now.duration_since(self.held_at) < tuning::HELD_TASK_MESSAGE_TTL
    }
}

impl HeldTaskMessages {
    pub(crate) fn new(byte_cap: usize) -> Self {
        Self {
            byte_cap,
            bytes: 0,
            entries: VecDeque::new(),
        }
    }

    pub(crate) fn push(&mut self, bytes: usize, event: SurfacedEvent) {
        let now = Instant::now();
        self.drop_expired(now);
        if !self.fits(bytes, task_sender(&event.event)) {
            return;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push_back(Entry {
            bytes,
            held_at: now,
            event,
        });
        if self.entries.len() > tuning::HELD_TASK_MESSAGES_CAP {
            self.drop_from_the_busiest();
        }
    }

    fn drop_expired(&mut self, now: Instant) {
        self.entries.retain(|entry| entry.is_live(now));
        self.bytes = self.entries.iter().map(|entry| entry.bytes).sum();
    }

    fn fits(&self, bytes: usize, sender: Option<AuthorKey>) -> bool {
        let under = |held: usize, cap: usize| held == 0 || held.saturating_add(bytes) <= cap;
        let of_sender = self
            .entries
            .iter()
            .filter(|entry| task_sender(&entry.event.event) == sender);
        let held_by_sender = of_sender.map(|entry| entry.bytes).sum();
        under(self.bytes, self.byte_cap) && under(held_by_sender, tuning::HELD_SENDER_BYTES_CAP)
    }

    fn drop_from_the_busiest(&mut self) {
        let mut counts: HashMap<AuthorKey, usize> = HashMap::new();
        for entry in &self.entries {
            if let Some(sender) = task_sender(&entry.event.event) {
                *counts.entry(sender).or_default() += 1;
            }
        }
        let most = counts.values().copied().max().unwrap_or_default();
        let is_busiest = |entry: &Entry| {
            task_sender(&entry.event.event).is_some_and(|sender| counts.get(&sender) == Some(&most))
        };
        let victim = self.entries.iter().rposition(is_busiest);
        if let Some(entry) = victim.and_then(|index| self.entries.remove(index)) {
            self.bytes = self.bytes.saturating_sub(entry.bytes);
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &SurfacedEvent> {
        let now = Instant::now();
        let live = self.entries.iter().filter(move |entry| entry.is_live(now));
        live.map(|entry| &entry.event)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}
