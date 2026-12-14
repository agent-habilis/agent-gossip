use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

/// Connections that may wait for their first token at one time. Each one also leaves on its
/// deadline. A new one past the cap drops the oldest one that had [`MIN_STAY`], so that idle peers
/// cannot refuse a peer that sends its token at once. With no such one, the new one is refused,
/// so that a flood cannot push out a peer before its token arrives.
pub(super) const UNPAIRED_CAP: usize = 16;

const MIN_STAY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Unpaired {
    waiting: Mutex<Waiting>,
}

#[derive(Default)]
struct Waiting {
    next: u64,
    queue: VecDeque<(u64, Instant, oneshot::Sender<()>)>,
}

/// A place in the queue. `evicted` resolves when a newer connection takes it, and at once when the
/// queue refused it.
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
        let oldest = waiting.queue.front();
        if waiting.queue.len() == UNPAIRED_CAP
            && oldest.is_some_and(|(_, since, _)| since.elapsed() >= MIN_STAY)
        {
            waiting.queue.pop_front();
        }
        if waiting.queue.len() < UNPAIRED_CAP {
            waiting.queue.push_back((id, Instant::now(), keep));
        }
        Place { id, evicted }
    }

    pub(super) fn leave(&self, id: u64) {
        let mut waiting = self.lock();
        waiting.queue.retain(|(waiting_id, ..)| *waiting_id != id);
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

    use super::{MIN_STAY, Place, UNPAIRED_CAP, Unpaired};

    #[test]
    fn a_flood_does_not_evict_a_place_that_is_young() {
        let unpaired = Unpaired::default();
        let mut honest = unpaired.enter();
        let _flood: Vec<_> = (0..UNPAIRED_CAP).map(|_| unpaired.enter()).collect();
        assert_eq!(
            honest.evicted.try_recv(),
            Err(TryRecvError::Empty),
            "a peer that just came in had no time to send its token"
        );
    }

    #[test]
    fn a_place_that_had_its_time_goes_to_a_new_one() {
        let unpaired = Unpaired::default();
        let mut places: Vec<_> = (0..UNPAIRED_CAP).map(|_| unpaired.enter()).collect();
        std::thread::sleep(MIN_STAY);

        let mut new = unpaired.enter();
        assert_eq!(
            (places[0].evicted.try_recv(), new.evicted.try_recv()),
            (Err(TryRecvError::Closed), Err(TryRecvError::Empty)),
            "16 idle peers would refuse each new one"
        );
    }

    #[test]
    fn a_full_queue_keeps_its_cap() {
        let unpaired = Unpaired::default();
        let mut places: Vec<_> = (0..10 * UNPAIRED_CAP).map(|_| unpaired.enter()).collect();

        let waits = |place: &mut Place| place.evicted.try_recv() == Err(TryRecvError::Empty);
        let kept = places.iter_mut().map(waits).filter(|waits| *waits).count();
        assert_eq!(kept, UNPAIRED_CAP, "10 times the cap came in");
    }
}
