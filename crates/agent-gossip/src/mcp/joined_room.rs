use super::MeshRef;
use super::daemon_bridge::ResolvedDaemon;

/// The room a create or a join ends in.
pub(crate) enum JoinedRoom {
    /// A daemon just started, known by the identity it printed.
    Started(MeshRef),
    /// The daemon this session already ran in the room, as the join found it.
    Running(ResolvedDaemon),
}

impl JoinedRoom {
    /// The room's identity, and its daemon when the join already holds it.
    pub(crate) fn into_parts(self) -> (MeshRef, Option<ResolvedDaemon>) {
        match self {
            Self::Started(mesh) => (mesh, None),
            Self::Running(daemon) => (MeshRef::from(&daemon), Some(daemon)),
        }
    }
}
