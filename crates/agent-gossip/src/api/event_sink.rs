use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::Notify;
use tokio::sync::mpsc::error::TryRecvError;

pub(crate) const EVENT_FEED_CAP: usize = 256;

/// An event that a full feed may evict. A `Lost` stays: a consumer that misses it keeps a mesh
/// that is gone, and no later event tells it so.
pub trait Evictable: Sized {
    fn is_lost(&self) -> bool;

    /// The marker a consumer gets when the feed dropped `count` events since its last read.
    fn events_lost(count: u64) -> Self;
}

/// What a read decides on. 1 lock holds all of it, so the count of drops and the queue that
/// they left agree at each read.
struct Feed<T> {
    queue: VecDeque<T>,
    closed: bool,
    dropped: u64,
    reported: u64,
}

struct Shared<T> {
    feed: Mutex<Feed<T>>,
    ready: Notify,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, Feed<T>> {
        self.feed
            .lock()
            .expect("a panic while the feed lock is held would poison it, so the lock is never taken across one")
    }
}

pub(crate) struct EventSink<T> {
    shared: Arc<Shared<T>>,
}

/// The consumer side of a feed. Its own type, not a channel receiver, so a full feed can evict
/// the oldest event that is not a `Lost`, which a channel cannot do.
pub struct EventReceiver<T> {
    shared: Arc<Shared<T>>,
}

pub(crate) fn event_feed<T>() -> (EventSink<T>, EventReceiver<T>) {
    let shared = Arc::new(Shared {
        feed: Mutex::new(Feed {
            queue: VecDeque::with_capacity(EVENT_FEED_CAP),
            closed: false,
            dropped: 0,
            reported: 0,
        }),
        ready: Notify::new(),
    });
    (
        EventSink {
            shared: Arc::clone(&shared),
        },
        EventReceiver { shared },
    )
}

impl<T: Evictable> EventSink<T> {
    pub(crate) fn publish(&self, event: T) {
        let mut feed = self.shared.lock();
        if feed.queue.len() >= EVENT_FEED_CAP {
            let evicted = feed
                .queue
                .iter()
                .position(|queued| !queued.is_lost())
                .unwrap_or(0);
            feed.queue.remove(evicted);
            feed.dropped = feed.dropped.saturating_add(1);
        }
        feed.queue.push_back(event);
        drop(feed);
        self.shared.ready.notify_one();
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.shared.lock().dropped
    }
}

impl<T> Drop for EventSink<T> {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.ready.notify_one();
    }
}

impl<T> std::fmt::Debug for EventReceiver<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventReceiver").finish_non_exhaustive()
    }
}

impl<T: Evictable> EventReceiver<T> {
    /// The next item of the feed: the drops since the last marker, once, as the marker event, else
    /// the oldest event. The marker takes no queue slot, so a full feed never evicts it.
    fn take_next(&mut self) -> Result<T, TryRecvError> {
        let mut feed = self.shared.lock();
        if feed.dropped > feed.reported {
            let count = feed.dropped - feed.reported;
            feed.reported = feed.dropped;
            return Ok(T::events_lost(count));
        }
        match feed.queue.pop_front() {
            Some(event) => Ok(event),
            None if feed.closed => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }

    pub async fn recv(&mut self) -> Option<T> {
        loop {
            match self.take_next() {
                Ok(event) => return Some(event),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => self.shared.ready.notified().await,
            }
        }
    }

    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        self.take_next()
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::error::TryRecvError;

    use super::{EVENT_FEED_CAP, Evictable, event_feed};

    impl Evictable for usize {
        fn is_lost(&self) -> bool {
            false
        }

        fn events_lost(count: u64) -> Self {
            usize::try_from(count).expect("a test count fits in usize")
        }
    }

    #[derive(Debug, PartialEq)]
    enum Feed {
        Found(usize),
        Lost(usize),
        EventsLost(u64),
    }

    impl Evictable for Feed {
        fn is_lost(&self) -> bool {
            matches!(self, Feed::Lost(_))
        }

        fn events_lost(count: u64) -> Self {
            Feed::EventsLost(count)
        }
    }

    /// A consumer that lost events is told how many, before the next event, so it can list again.
    #[test]
    fn a_full_feed_tells_the_consumer_how_many_it_lost() {
        let (sink, mut rx) = event_feed::<Feed>();
        for index in 0..EVENT_FEED_CAP {
            sink.publish(Feed::Lost(index));
        }
        sink.publish(Feed::Found(9999));
        assert_eq!(
            rx.try_recv().expect("the marker comes first"),
            Feed::EventsLost(1),
            "one event was lost, and the marker says so before the next event"
        );
        assert_eq!(
            rx.try_recv()
                .expect("the next real event follows the marker"),
            Feed::Lost(1),
            "the event after the marker is the oldest that was kept"
        );
    }

    /// The invariant of a consumer: each jump in what it reads comes right after a marker that
    /// counts it. The publisher runs on its own thread and passes the cap, so it evicts while the
    /// consumer reads.
    #[test]
    fn each_gap_that_a_concurrent_consumer_reads_follows_its_marker() {
        const PUBLISHED: usize = 100_000;
        let (sink, mut rx) = event_feed::<Feed>();
        let publisher = std::thread::spawn(move || {
            for index in 0..PUBLISHED {
                sink.publish(Feed::Found(index));
            }
        });
        let (mut next, mut pending, mut lost, mut delivered) = (0, 0, 0, 0);
        loop {
            match rx.try_recv() {
                Ok(Feed::EventsLost(count)) => {
                    let count = usize::try_from(count).expect("a test count fits in usize");
                    pending += count;
                    lost += count;
                }
                Ok(Feed::Found(index)) => {
                    assert_eq!(index, next + pending, "a gap came with no marker before it");
                    next = index + 1;
                    pending = 0;
                    delivered += 1;
                }
                Ok(Feed::Lost(index)) => panic!("the publisher sends no Lost, got {index}"),
                Err(TryRecvError::Empty) => std::thread::yield_now(),
                Err(TryRecvError::Disconnected) => break,
            }
        }
        publisher.join().expect("the publisher thread ends");
        assert_eq!(
            delivered + lost,
            PUBLISHED,
            "each event is delivered or counted"
        );
    }

    /// Without a drop, the stream carries no marker: the stream a consumer reads does not change.
    #[test]
    fn a_feed_with_no_drop_sends_no_marker() {
        let (sink, mut rx) = event_feed::<Feed>();
        sink.publish(Feed::Found(1));
        sink.publish(Feed::Found(2));
        assert_eq!(
            rx.try_recv().expect("the first event"),
            Feed::Found(1),
            "the first event is delivered as sent"
        );
        assert_eq!(
            rx.try_recv().expect("the second event"),
            Feed::Found(2),
            "the second event follows the first"
        );
        assert!(rx.try_recv().is_err(), "no marker when nothing was dropped");
    }

    /// A `Lost` published into a full feed still reaches the consumer: a consumer that misses it
    /// keeps a mesh that is gone.
    #[test]
    fn a_lost_event_survives_a_full_feed() {
        let (sink, mut rx) = event_feed::<Feed>();
        for index in 0..EVENT_FEED_CAP {
            sink.publish(Feed::Found(index));
        }
        sink.publish(Feed::Lost(7));
        let mut delivered = Vec::new();
        while let Ok(event) = rx.try_recv() {
            delivered.push(event);
        }
        assert!(
            delivered.contains(&Feed::Lost(7)),
            "a consumer that misses a Lost keeps a mesh that is gone"
        );
    }

    /// A full feed evicts its oldest event first, keeps the newest `EVENT_FEED_CAP`, and counts
    /// every eviction.
    #[test]
    fn a_full_feed_evicts_the_oldest_and_counts_it() {
        let (sink, mut rx) = event_feed::<usize>();
        for index in 0..10 * EVENT_FEED_CAP {
            sink.publish(index);
        }
        let mut held = Vec::new();
        while let Ok(event) = rx.try_recv() {
            held.push(event);
        }
        let marker = 9 * EVENT_FEED_CAP;
        let mut expected: Vec<usize> = vec![marker];
        expected.extend(9 * EVENT_FEED_CAP..10 * EVENT_FEED_CAP);
        assert_eq!(
            held, expected,
            "the marker counts the evicted events, then the feed holds the newest, in order"
        );
        assert_eq!(
            sink.dropped(),
            u64::try_from(9 * EVENT_FEED_CAP).expect("9 times the cap fits in u64"),
            "every event past the cap is evicted and counted"
        );
    }

    /// A full feed of `Lost` events still evicts, the oldest first, so the feed stays bounded.
    #[test]
    fn a_feed_of_lost_events_evicts_the_oldest() {
        let (sink, mut rx) = event_feed::<Feed>();
        for index in 0..=EVENT_FEED_CAP {
            sink.publish(Feed::Lost(index));
        }
        let marker = rx
            .try_recv()
            .expect("publishing past the cap leaves at least one event to receive");
        assert_eq!(
            marker,
            Feed::EventsLost(1),
            "the marker counts the one Lost evicted"
        );
        let first = rx.try_recv().expect("the kept events follow the marker");
        assert_eq!(first, Feed::Lost(1), "the oldest Lost is the one evicted");
    }
}
