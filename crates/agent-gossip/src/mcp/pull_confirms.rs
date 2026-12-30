use std::sync::Mutex;

use rmcp::model::RequestId;

use super::daemon_bridge::{DaemonTuning, ResolvedDaemon};
use super::{agent_gossip_server, daemon_bridge};
use crate::a2a::cursor::Cursor;
use crate::a2a::ipc_command::IpcCommand;

/// The pull whose answer is on its way to the client, and the `ack` that follows it.
///
/// The daemon keeps the messages of a pull unread until its `ack`. Only the transport knows that an
/// answer went out: the service drops the answer to a call that the client cancelled, after the
/// handler returned. So the handler leaves the `ack` here and the transport sends it.
pub(crate) struct PullConfirms {
    tuning: DaemonTuning,
    /// One slot: the daemon serves a pull only when the one before is confirmed or given up, so a
    /// newer pull makes the older one void. The slot of a dropped answer stays until then.
    pending: Mutex<Option<PendingPull>>,
    /// Held from before the answer is written until its `ack` is in, so a read that follows the
    /// answer at once does not get the same messages.
    confirming: tokio::sync::Mutex<()>,
}

pub(crate) struct PendingPull {
    pub(crate) request: RequestId,
    pub(crate) daemon: ResolvedDaemon,
    pub(crate) through: Cursor,
}

impl PullConfirms {
    pub(crate) fn new(tuning: DaemonTuning) -> Self {
        Self {
            tuning,
            pending: Mutex::new(None),
            confirming: tokio::sync::Mutex::new(()),
        }
    }

    /// The answer to `pull.request` holds the messages up to `pull.through`.
    pub(crate) fn expect_answer(&self, pull: PendingPull) {
        *self
            .pending
            .lock()
            .expect("nothing panics while it holds the slot") = Some(pull);
    }

    /// The pull that `request` answers, if it is one.
    pub(crate) fn take(&self, request: &RequestId) -> Option<PendingPull> {
        self.pending
            .lock()
            .expect("nothing panics while it holds the slot")
            .take_if(|pull| pull.request == *request)
    }

    /// Wait until no `ack` is between its answer and the daemon.
    pub(crate) async fn settled(&self) {
        drop(self.confirming.lock().await);
    }

    /// Write the answer to `pull` with `write`, then confirm it. A failed `ack` is only logged: the
    /// messages come again on the next fetch, which is better than losing them.
    pub(crate) async fn confirm_after<E>(
        &self,
        pull: PendingPull,
        write: impl Future<Output = Result<(), E>>,
    ) -> Result<(), E> {
        let _confirming = self.confirming.lock().await;
        write.await?;
        let through = pull.through;
        let ack = IpcCommand::Ack {
            mesh: pull.daemon.mesh.clone(),
            through,
        };
        let reply = daemon_bridge::send_ipc(&self.tuning, &pull.daemon, &ack).await;
        if let Err(error) = reply.and_then(|raw| agent_gossip_server::parse_ipc_reply(&raw)) {
            tracing::warn!(target: "agent_gossip::a2a", %through, %error, "the read was not confirmed");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use futures_util::poll;
    use habilis_network::protocol::{MeshId, Nickname};
    use rmcp::model::RequestId;
    use tokio::sync::oneshot;

    use super::{PendingPull, PullConfirms};
    use crate::mcp::daemon_bridge::{DaemonTuning, ResolvedDaemon};

    fn pull(request: i64) -> PendingPull {
        PendingPull {
            request: RequestId::Number(request),
            daemon: ResolvedDaemon {
                mesh: MeshId::from("test"),
                name: "test".to_owned(),
                nickname: Nickname::try_new("me").expect("a plain word is a nickname"),
                pubkey: None,
                peer_count: 0,
                state_file: std::path::PathBuf::new(),
                superseded_by: None,
            },
            through: "0000000000000001.1".parse().expect("a cursor"),
        }
    }

    fn confirms() -> PullConfirms {
        PullConfirms::new(DaemonTuning {
            directory_private: false,
            ping_window_secs: 1,
            longpoll_max_ms: 1,
        })
    }

    #[test]
    fn only_the_answer_to_the_pull_takes_it() {
        let pulls = confirms();
        pulls.expect_answer(pull(1));
        pulls.expect_answer(pull(2));
        assert!(
            pulls.take(&RequestId::Number(1)).is_none(),
            "a newer pull makes the older one void"
        );
        assert!(
            pulls.take(&RequestId::Number(2)).is_some(),
            "this answer carries the messages"
        );
        assert!(
            pulls.take(&RequestId::Number(2)).is_none(),
            "one answer confirms once"
        );
    }

    /// The write fails here, so the test needs no daemon to take an `ack`.
    #[tokio::test]
    async fn a_read_waits_while_an_answer_is_on_its_way() {
        let pulls = confirms();
        let (written, write) = oneshot::channel::<()>();
        let mut confirming = pin!(pulls.confirm_after(pull(1), write));
        assert!(
            poll!(&mut confirming).is_pending(),
            "the client did not take the answer yet"
        );
        let mut read = pin!(pulls.settled());
        assert!(
            poll!(&mut read).is_pending(),
            "the daemon would serve the same messages again"
        );
        drop(written);
        assert!(
            confirming.await.is_err(),
            "an answer that did not go out is not confirmed"
        );
        read.await;
    }
}
