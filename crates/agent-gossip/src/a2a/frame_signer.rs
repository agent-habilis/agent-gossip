use habilis_network::embed::EventLoopState;
use habilis_network::protocol::meshes::FrameMacKey;
use habilis_network::protocol::{Identity, Message, Verified};

/// The identity and the frame key of this node, read together: a peer of a password mesh drops a
/// frame that was signed without the key. A copy, not a borrow: a caller signs shards while it
/// changes the state.
pub(crate) struct FrameSigner {
    identity: Identity,
    mac_key: Option<FrameMacKey>,
}

impl FrameSigner {
    pub(crate) fn of(state: &EventLoopState) -> Self {
        Self {
            identity: state.identity().clone(),
            mac_key: state.frame_mac_key().cloned(),
        }
    }

    pub(crate) fn sign(&self, message: Message) -> Verified {
        message.sign(&self.identity, self.mac_key.as_ref())
    }
}
