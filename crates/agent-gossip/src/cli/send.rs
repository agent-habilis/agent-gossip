use anyhow::Result;
use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::ipc;
use habilis_network::runtime::ipc::{Addressed, IpcError};
use serde::Serialize;

use super::session;

/// [`habilis_network::runtime::ipc::send`] with this CLI's remedy appended.
///
/// The engine reports only the fact ([`IpcError::NoDaemon`]) — it has no commands to name
/// — so the "start one with …" half is composed here, beside the commands it
/// names. Rebuilt into a single message rather than an `anyhow` context layer:
/// context prepends, which would invert the fact-then-remedy order the operator
/// reads (and that `--output json`'s stderr contract pins).
pub(crate) async fn send<Payload>(command: &Payload, nickname: &Nickname) -> Result<String>
where
    Payload: Serialize + Addressed,
{
    warn_of_health(command.mesh_id().map(MeshId::as_str), nickname);
    ipc::send(&crate::runtime_base(), command, nickname)
        .await
        .map_err(|error| {
            let IpcError::NoDaemon(no_daemon) = error else {
                return anyhow::Error::from(error);
            };
            anyhow::anyhow!(
                "{no_daemon} Start one with `agent-gossip create` or \
                 `agent-gossip join {{hash}} --nickname {nickname}`."
            )
        })
}

/// Say, before the command goes out, that its daemon runs another binary or answers nothing: the
/// command that follows can then wait on that daemon with no other word.
fn warn_of_health(mesh: Option<&str>, nickname: &Nickname) {
    let Some((pid, health)) = session::health_of(mesh, nickname.as_str()) else {
        return;
    };
    let lines = [health.silence(pid), health.version_gap(crate::version())];
    for line in lines.into_iter().flatten() {
        crate::status::warn(&format!("<{nickname}>: {line}."));
    }
}
