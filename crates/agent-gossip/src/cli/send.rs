use anyhow::Result;
use habilis_network::protocol::Nickname;
use habilis_network::runtime::ipc;
use habilis_network::runtime::ipc::IpcError;

use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::ipc_frame::Numbered;

/// [`habilis_network::runtime::ipc::send`] with this CLI's remedy appended.
///
/// The engine reports only the fact ([`IpcError::NoDaemon`]) — it has no commands to name
/// — so the "start one with …" half is composed here, beside the commands it
/// names. Rebuilt into a single message rather than an `anyhow` context layer:
/// context prepends, which would invert the fact-then-remedy order the operator
/// reads (and that `--output json`'s stderr contract pins).
pub(crate) async fn send(command: &IpcCommand, nickname: &Nickname) -> Result<String> {
    ipc::send(&crate::runtime_base(), &Numbered::new(command), nickname)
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
