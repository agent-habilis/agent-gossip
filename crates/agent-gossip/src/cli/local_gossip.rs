/// A gossip that a daemon of this machine is in.
#[derive(Debug)]
pub(super) struct LocalGossip {
    pub(super) mesh: String,
    pub(super) name: Option<String>,
}
