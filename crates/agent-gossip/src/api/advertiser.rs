use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use habilis_network::ops::directory;
use habilis_network::protocol::{LookupOpts, MeshId, MeshName};
pub(crate) use habilis_network::runtime::DIRECTORY_ADVERTISER_COHOST;
use habilis_network::runtime::{EventLoopConfig, LiveCount};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time;

/// How long the leave of a session waits, after its own goodbye, for the listing task to leave the directory.
const LEAVE_WAIT: Duration = Duration::from_secs(2);

/// Spawn the directory re-broadcast task for `cfg`'s mesh: wire a fresh
/// live-peer counter into `cfg.live_count`, then re-send the
/// mesh's id (with that count) into `directory` every
/// `ADVERTISE_INTERVAL` over the mesh's own `lookups`. The owner ends it with
/// [`Advertiser::stop`], so that the directory session says goodbye. A
/// directory-join failure logs and ends the task — the mesh is unaffected,
/// just unlisted.
pub(crate) struct Advertiser {
    stop: Option<oneshot::Sender<()>>,
    /// `None` when [`Advertiser::stop`] took it: the task then ends by itself.
    task: Option<JoinHandle<()>>,
}

impl Advertiser {
    pub(crate) fn spawn<Advertise>(
        advertise: impl FnOnce(oneshot::Receiver<()>) -> Advertise,
    ) -> Self
    where
        Advertise: Future<Output = ()> + Send + 'static,
    {
        let (stop, stopped) = oneshot::channel();
        Self {
            stop: Some(stop),
            task: Some(tokio::spawn(advertise(stopped))),
        }
    }

    /// Ends the listing: the task leaves the directory by itself. Nothing waits for it here.
    pub(crate) fn signal_stop(&mut self) {
        drop(self.stop.take());
    }

    /// Ends the listing and waits for the leave of the directory, [`LEAVE_WAIT`] at most. After that the task
    /// goes on by itself: an abort would close nothing.
    pub(crate) async fn stop(mut self) {
        self.signal_stop();
        let Some(task) = self.task.take() else { return };
        if time::timeout(LEAVE_WAIT, task).await.is_err() {
            tracing::warn!(target: "agent_gossip::directory", "the directory is not left yet");
        }
    }
}

impl fmt::Debug for Advertiser {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Advertiser").finish_non_exhaustive()
    }
}

// The fallback of an owner that is dropped with no stop: a bare `JoinHandle`
// keeps running, and we must stop re-broadcasting a mesh we have left. Owning
// the abort here is also what lets `InProcessSession` have no `Drop` of its own —
// which it cannot have, because `leave(self)` moves its `Node` out.
impl Drop for Advertiser {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// The count starts at one: the advertiser itself is a live peer.
pub(crate) fn initial_live_count() -> LiveCount {
    let live_count = LiveCount::default();
    live_count.store(1, Ordering::Relaxed);
    live_count
}

/// How an advertiser reaches its directory: the name, the lookups that meet it, and the runtime base of
/// the call that created the advertised mesh, so that the directory session writes its files there too.
pub(crate) struct DirectoryRoute {
    pub(crate) directory: MeshName,
    pub(crate) lookups: LookupOpts,
    pub(crate) base: PathBuf,
}

pub(crate) fn spawn_advertiser(
    config: &EventLoopConfig,
    live_count: LiveCount,
    route: DirectoryRoute,
) -> Advertiser {
    let mesh_id = config.mesh_id().clone();
    // Reach the directory over the advertised mesh's own lookups, so an
    // mDNS-only mesh advertises over mDNS only (no DHT/relay touched) and
    // discoverers must use the same lookups to meet.
    let next_ad = move || ad_with_peers(&mesh_id, live_count.load(Ordering::Relaxed)).to_body();
    Advertiser::spawn(|stopped| super::directory::advertise(route, next_ad, stopped))
}

/// `Ad` has no constructor, so the ad is built through its validating `Deserialize`.
fn ad_with_peers(id: &MeshId, peers: usize) -> directory::Ad {
    serde_json::from_value(serde_json::json!({ "id": id, "peers": peers }))
        .expect("a mesh id and a peer count make a valid ad")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tokio::time;

    use super::Advertiser;

    #[tokio::test(start_paused = true)]
    async fn a_stop_that_runs_out_of_time_leaves_the_task_to_end_by_itself() {
        let ended = Arc::new(AtomicBool::new(false));
        let end = Arc::clone(&ended);
        let advertiser = Advertiser::spawn(|stopped| async move {
            let _dropped = stopped.await;
            time::sleep(Duration::from_secs(60)).await;
            end.store(true, Ordering::Relaxed);
        });
        advertiser.stop().await;
        assert!(
            !ended.load(Ordering::Relaxed),
            "the caller has a bound of its own, so it cannot wait for a slow leave"
        );
        time::sleep(Duration::from_secs(61)).await;
        assert!(
            ended.load(Ordering::Relaxed),
            "an abort at the bound closes nothing, so the task must live on"
        );
    }
}
