use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::sync::{Mutex, MutexGuard};
use std::task::Context;

use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use tokio::io::AsyncWriteExt;

/// The HTTP connection to the origin over 1 QUIC stream. It ends by itself after its 1 answer.
type OriginConnection = Pin<Box<dyn Future<Output = hyper::Result<()>> + Send>>;

/// The 2 ends of a connection that stops being HTTP. Each one gives its raw stream after the 101 is
/// through.
pub(super) struct Upgrade {
    pub(super) client: OnUpgrade,
    pub(super) origin: OnUpgrade,
}

/// The connection to the origin of the request that a local connection serves. HTTP/1.1 has 1 request
/// at a time, so 1 place is enough. The future of the local connection runs what is here: with it
/// everything ends when the client leaves.
#[derive(Default)]
pub(super) struct OriginSlot(Mutex<Running>);

#[derive(Default)]
struct Running {
    connection: Option<OriginConnection>,
    upgrade: Option<Upgrade>,
}

impl Running {
    fn poll_connection(&mut self, context: &mut Context<'_>) {
        if let Some(connection) = &mut self.connection
            && connection.as_mut().poll(context).is_ready()
        {
            self.connection = None;
        }
    }
}

impl OriginSlot {
    fn running(&self) -> MutexGuard<'_, Running> {
        self.0
            .lock()
            .expect("no holder of this lock can panic: it only sets and polls")
    }

    pub(super) fn connect(&self, connection: OriginConnection) {
        self.running().connection = Some(connection);
    }

    pub(super) fn upgrade(&self, upgrade: Option<Upgrade>) {
        self.running().upgrade = upgrade;
    }

    pub(super) fn take_upgrade(&self) -> Option<Upgrade> {
        self.running().upgrade.take()
    }

    /// Run `future` to its end, and the connection to the origin beside it.
    pub(super) async fn run_beside<Served: Future>(&self, future: Served) -> Served::Output {
        let mut future = pin!(future);
        poll_fn(|context| {
            // First the future: it can put a connection here that must run at once.
            let served = future.as_mut().poll(context);
            self.running().poll_connection(context);
            served
        })
        .await
    }
}

impl Upgrade {
    /// Copy raw bytes in both directions until 1 side ends. A client that is gone looks the same as
    /// one that closed only its write side, so the other direction ends too.
    pub(super) async fn splice(self) -> hyper::Result<()> {
        let (client, origin) = tokio::try_join!(self.client, self.origin)?;
        let (mut client_read, mut client_write) = tokio::io::split(TokioIo::new(client));
        let (mut origin_read, mut origin_write) = tokio::io::split(TokioIo::new(origin));
        tokio::select! {
            _ = tokio::io::copy(&mut client_read, &mut origin_write) => {
                let _ = origin_write.shutdown().await;
            }
            _ = tokio::io::copy(&mut origin_read, &mut client_write) => {
                let _ = client_write.shutdown().await;
            }
        }
        Ok(())
    }
}
