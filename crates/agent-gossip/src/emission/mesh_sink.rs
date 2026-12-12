use habilis_network::embed::{NodeEvent, NodeSink};
use habilis_network::protocol::MeshId;

use super::Output;

/// An `Output` as the engine's sink for a caller that knows the mesh it works in.
pub(crate) struct MeshSink<'caller> {
    pub(crate) output: &'caller Output,
    pub(crate) mesh: &'caller MeshId,
}

impl NodeSink for MeshSink<'_> {
    fn emit(&self, event: NodeEvent) {
        self.output.node_event(Some(self.mesh), event);
    }
}
