use std::collections::{HashMap, VecDeque};

use habilis_network::protocol::AuthorKey;

use crate::a2a::surfaced_event::{SurfacedEvent, task_sender};
use crate::a2a::tuning;

/// The inbound task messages that the event ring dropped, oldest first. It holds at most
/// [`tuning::HELD_TASK_MESSAGES_CAP`] of them and `byte_cap` bytes. When full, the sender that
/// holds the most loses its newest one, so a flood does not take a message that is already held.
/// One message stays even when it alone is over the byte cap.
pub(crate) struct HeldTaskMessages {
    byte_cap: usize,
    bytes: usize,
    entries: VecDeque<(usize, SurfacedEvent)>,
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
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push_back((bytes, event));
        while self.entries.len() > tuning::HELD_TASK_MESSAGES_CAP {
            self.drop_from_the_largest(|_| 1);
        }
        while self.bytes > self.byte_cap && self.entries.len() > 1 {
            self.drop_from_the_largest(|size| size);
        }
    }

    fn drop_from_the_largest(&mut self, weight: fn(usize) -> usize) {
        let mut totals: HashMap<AuthorKey, usize> = HashMap::new();
        for (bytes, item) in &self.entries {
            if let Some(sender) = task_sender(&item.event) {
                *totals.entry(sender).or_default() += weight(*bytes);
            }
        }
        let largest = totals.values().copied().max().unwrap_or_default();
        let is_largest = |(_, item): &(usize, SurfacedEvent)| {
            task_sender(&item.event).is_some_and(|sender| totals.get(&sender) == Some(&largest))
        };
        let victim = self.entries.iter().rposition(is_largest);
        if let Some((bytes, _)) = victim.and_then(|index| self.entries.remove(index)) {
            self.bytes = self.bytes.saturating_sub(bytes);
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &SurfacedEvent> {
        self.entries.iter().map(|(_, event)| event)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}
