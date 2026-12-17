use serde::Serialize;

use super::MeshRef;
use crate::update_check::UpdateNotice;

/// What `create_gossip`, `join_gossip` and `topic_gossip` return after a new
/// join: the session identity, plus `update` when the version check found a
/// newer release. The field is left out, not `null`, when there is nothing to
/// show.
#[derive(Debug, Serialize)]
pub(crate) struct JoinedResult {
    #[serde(flatten)]
    pub(crate) mesh: MeshRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update: Option<UpdateNotice>,
}
