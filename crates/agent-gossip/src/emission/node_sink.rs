use std::sync::Arc;

use habilis_network::embed::NodeEvent;
use habilis_network::protocol::MeshId;

use super::{InMesh, Output, PingPeer, StateChangedParams};

impl Output {
    /// Render the engine's [`NodeEvent`] through the matching `Output` method, so the stdout
    /// JSON and tap forms stay byte-identical. `mesh` is the id that `Ready` carried: the
    /// frames of the engine hold only a tag of it. `Ready` is not rendered here: the app
    /// splices its startup diagnostics into it.
    pub(crate) fn node_event(&self, mesh: Option<&MeshId>, event: NodeEvent) {
        match event {
            NodeEvent::Info(message) => self.info(&message),
            NodeEvent::Error(message) => self.error(&message),
            NodeEvent::PeerTimeout {
                nickname,
                key,
                last_seen_secs_ago,
            } => self.peer_timeout(&nickname, &key, last_seen_secs_ago),
            NodeEvent::PeerReturn { nickname, key } => self.peer_return(&nickname, &key),
            NodeEvent::Presence { message, peer, .. } => {
                if let Some(mesh) = mesh {
                    self.print_presence(
                        InMesh {
                            mesh,
                            message: &message,
                        },
                        &peer,
                    );
                }
            }
            NodeEvent::PingReport { peers, known } => self.ping_report(
                peers
                    .into_iter()
                    .map(|(nickname, rtt_ms)| PingPeer { nickname, rtt_ms })
                    .collect(),
                known,
            ),
            NodeEvent::StateChanged {
                channel,
                event,
                document,
                is_self,
            } => {
                if let Some(mesh) = mesh {
                    self.state_changed(StateChangedParams {
                        mesh,
                        channel,
                        event: &event,
                        document: &Arc::new(document),
                        is_self,
                    });
                }
            }
            NodeEvent::Ready { .. } | _ => {}
        }
    }
}
