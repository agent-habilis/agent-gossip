//! The public `MeshSession` testkit: the crafted-message injector and the
//! index/reassembly probes the adversarial suite drives.
//!
//! These live here, not on the API itself, so the `adversarial` feature cannot
//! widen the curated public surface. They stay *inherent* methods on
//! `MeshSession`, so the suite calls them exactly as before with no import.

use crate::api::MeshSession;
use crate::harness::test_key::CraftedMsg;

impl MeshSession {
    /// Broadcast pre-built wire bytes **verbatim** into the mesh — no
    /// signing, no chain stamping. Test-only escape hatch (the `adversarial`
    /// feature) for injecting crafted/malicious messages a correct client
    /// would never produce, so the adversarial suite can prove receivers
    /// reject or flag them. Not part of the normal public API.
    ///
    /// # Errors
    /// Fails if the event loop has stopped.
    pub async fn inject_raw(&self, bytes: bytes::Bytes) -> Result<(), crate::api::SessionError> {
        self.core.inject_raw(bytes).await
    }

    /// Sign the crafted frame with the key of this node, as a member that lies about its
    /// nickname does. Adversarial-suite only.
    ///
    /// # Errors
    /// Fails if the event loop has stopped or the frame does not go out.
    pub async fn inject_as_self(
        &self,
        crafted: CraftedMsg,
    ) -> Result<(), crate::api::SessionError> {
        self.core.inject_as_self(crafted.into_message()).await
    }

    /// Simulate the gossip stream terminally ending (the daemon must
    /// resubscribe and recover on its own). Adversarial-suite only.
    ///
    /// # Errors
    /// Fails if the event loop has stopped.
    pub async fn sever_gossip(&self) -> Result<(), crate::api::SessionError> {
        self.core.sever_gossip().await
    }

    /// How many cached shard frames this node re-sent to requesters. Adversarial-suite only: it
    /// proves that a shard repair ask was served, whatever else delivers the body.
    ///
    /// # Errors
    /// Fails if the event loop has stopped.
    pub async fn shards_resent(&self) -> Result<usize, crate::api::SessionError> {
        self.core.shards_resent().await
    }

    /// Drop the next `count` task legs that arrive at this node, as a lossy overlay would: the
    /// frame is lost on the way, after its sender counted it as sent. Beats are not legs and are
    /// not dropped. Adversarial-suite only.
    ///
    /// # Errors
    /// Fails if the event loop has stopped.
    pub async fn drop_task_legs(&self, count: usize) -> Result<(), crate::api::SessionError> {
        self.core.drop_task_legs(count).await
    }

    /// The seal key of the member `key`, or `None` while the engine does not hold it.
    /// Adversarial-suite only: the suite seals a crafted frame to an honest member with it.
    ///
    /// # Errors
    /// Fails if the event loop has stopped.
    pub async fn seal_key_of(
        &self,
        key: habilis_network::protocol::AuthorKey,
    ) -> Result<Option<habilis_network::x25519_dalek::PublicKey>, crate::api::SessionError> {
        self.core.seal_key_of(key).await
    }

    /// Snapshot the reassembly store's accounting
    /// `(groups, total_bytes, max_author_bytes)`. Adversarial-suite only —
    /// lets it assert crafted shard streams stay inside the byte budgets.
    ///
    /// # Errors
    /// Fails if the event loop has stopped.
    pub async fn reassembly_stats(
        &self,
    ) -> Result<(usize, usize, usize), crate::api::SessionError> {
        self.core.reassembly_stats().await
    }
}
