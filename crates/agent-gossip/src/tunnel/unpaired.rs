use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

use tokio::sync::oneshot;

/// Connections that may wait for their first token at one time. Each one also leaves on its
/// deadline. A new one past the cap drops the oldest, so that idle peers cannot refuse a peer
/// that sends its token at once.
pub(super) const UNPAIRED_CAP: usize = 16;

#[derive(Default)]
pub(super) struct Unpaired {
    waiting: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    next: u64,
    queue: VecDeque<(u64, oneshot::Sender<()>)>,
}

/// A place in the queue. `evicted` resolves when a newer connection takes it.
pub(super) struct Place {
    id: u64,
    pub(super) evicted: oneshot::Receiver<()>,
}

impl Unpaired {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting
            .lock()
            .expect("no code under this lock can panic, so it is never poisoned")
    }

    pub(super) fn enter(&self) -> Place {
        let mut waiting = self.lock();
        waiting.next += 1;
        let id = waiting.next;
        let (keep, evicted) = oneshot::channel();
        waiting.queue.push_back((id, keep));
        if waiting.queue.len() > UNPAIRED_CAP {
            waiting.queue.pop_front();
        }
        Place { id, evicted }
    }

    pub(super) fn leave(&self, id: u64) {
        let mut waiting = self.lock();
        waiting.queue.retain(|(waiting_id, _)| *waiting_id != id);
    }
}

impl Place {
    pub(super) fn id(&self) -> u64 {
        self.id
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::oneshot::error::TryRecvError;

    use super::{Place, UNPAIRED_CAP, Unpaired};

    #[test]
    fn a_full_queue_drops_the_oldest_place() {
        let unpaired = Unpaired::default();
        let mut places: Vec<_> = (0..10 * UNPAIRED_CAP).map(|_| unpaired.enter()).collect();

        let waits = |place: &mut Place| place.evicted.try_recv() == Err(TryRecvError::Empty);
        let kept = places.iter_mut().map(waits).filter(|waits| *waits).count();
        assert_eq!(kept, UNPAIRED_CAP, "10 times the cap came in");
    }
}
