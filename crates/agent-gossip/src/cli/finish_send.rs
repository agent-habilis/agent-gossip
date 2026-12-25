use anyhow::Result;
use habilis_network::protocol::MessageId;
use serde::Deserialize;

use super::reply;

/// Who refuses our nickname, as the reply to a send says it.
#[derive(Deserialize)]
struct Refusals {
    #[serde(default)]
    refused_by: usize,
    #[serde(default)]
    peers: usize,
}

/// Reduce an IPC send response (`msg` / `task`, same `{ok,id,error}`
/// shape) to the new message id, or a descriptive error. `what` names the
/// operation for the missing-id message.
pub(super) fn finish_send(response: &str, what: &str) -> Result<MessageId> {
    let reply = reply::accepted(response)?;
    let refusals: Refusals = serde_json::from_str(response)?;
    if refusals.refused_by > 0 {
        eprintln!(
            "warning: {} of {} peers do not accept your nickname, so your message does not reach them. Join with a \
             different nickname.",
            refusals.refused_by, refusals.peers
        );
    }
    reply
        .id
        .ok_or_else(|| anyhow::anyhow!("{what} response missing id"))
}
