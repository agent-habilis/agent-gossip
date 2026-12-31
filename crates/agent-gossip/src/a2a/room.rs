use habilis_network::ops::{MeshSender, SendRoomWatch};
use habilis_network::protocol::Nickname;
use n0_future::task::AbortOnDropHandle;
use tokio::sync::mpsc;
#[cfg(test)]
use tokio::sync::watch;

use crate::a2a::session_request::{QueueTurn, SessionRequest};

/// What the queue reads of the engine's room, which only the engine can make.
#[derive(Debug, Clone)]
pub(crate) struct Room {
    /// The peers that get a frame first can take more. A peer that is stalled does not count.
    pub(crate) has_room: bool,
    /// The peers that are stalled: they take data too slowly.
    pub(crate) stalled: Vec<Nickname>,
}

/// Follows the [`Room`] of the mesh.
#[derive(Clone)]
pub(crate) enum RoomWatch {
    Engine(SendRoomWatch),
    #[cfg(test)]
    Injected(watch::Receiver<Room>),
}

impl RoomWatch {
    pub(crate) fn of(sender: &MeshSender) -> Self {
        Self::Engine(sender.send_room())
    }

    /// The room now, which [`Self::changed`] waits to differ from.
    pub(crate) fn current(&mut self) -> Room {
        match self {
            Self::Engine(watch) => {
                let room = watch.current();
                Room {
                    has_room: room.has_room,
                    stalled: room.stalled.into_iter().map(|peer| peer.nickname).collect(),
                }
            }
            #[cfg(test)]
            Self::Injected(watch) => watch.borrow_and_update().clone(),
        }
    }

    /// Returns `false` once the mesh is closed.
    async fn changed(&mut self) -> bool {
        match self {
            Self::Engine(watch) => watch.changed().await.is_ok(),
            #[cfg(test)]
            Self::Injected(watch) => watch.changed().await.is_ok(),
        }
    }

    /// [`Self::changed`], with the room taken as seen: the engine holds a change back until then.
    async fn next_change(&mut self) -> bool {
        let open = self.changed().await;
        self.current();
        open
    }

    /// Tell the loop behind `wake` each change of the room, until the handle is dropped.
    pub(crate) fn report(mut self, wake: mpsc::Sender<SessionRequest>) -> AbortOnDropHandle<()> {
        AbortOnDropHandle::new(n0_future::task::spawn(async move {
            while self.next_change().await
                && wake
                    .send(SessionRequest::Queue(QueueTurn::RoomChanged))
                    .await
                    .is_ok()
            {}
        }))
    }
}
