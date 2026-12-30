use crate::topology::Topology;

/// Where the screen gets its snapshots from.
///
/// The screen calls these on the thread that draws and reads the keys, so none of them can block: a
/// source that asks a daemon does that on a thread of its own, and hands out what it has.
pub trait Source {
    /// The topology that took the place of the last one, if one did. The screen asks on each
    /// tick, and not while it is paused, so a source keeps only the newest one. A source that
    /// gets no answer hands out its last topology after [`Topology::lose`].
    fn poll(&mut self) -> Option<Topology>;

    /// Whether [`Source::switch`] gives another gossip, so that the footer tells the key.
    fn switches(&self) -> bool {
        false
    }

    /// A source with more than one gossip goes to the next one, and gives it. The key is `m`.
    fn switch(&mut self) -> Option<Topology> {
        None
    }
}
