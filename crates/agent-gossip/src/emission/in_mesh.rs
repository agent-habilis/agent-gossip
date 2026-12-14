use habilis_network::protocol::MeshId;
use habilis_network::protocol::messages::Authored;

/// A frame with the id of its mesh: the frame holds only a one-way tag of it, and each output
/// line names the mesh in full.
#[derive(Clone, Copy)]
pub(crate) struct InMesh<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) message: &'caller Authored,
}
