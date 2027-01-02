use anyhow::Result;

use super::args::AckOpts;
use crate::a2a::ipc_command::IpcCommand;

/// Confirm that the session read every event up to `--through`. Emits the raw IPC JSON
/// (`{ok, read_through}`), like `poll`.
pub(super) async fn ack(options: AckOpts) -> Result<()> {
    let AckOpts {
        session,
        through,
        run,
    } = options;
    let command = IpcCommand::Ack {
        mesh: session.gossip,
        through,
        run,
    };
    super::reply::send_printed(&command, &session.nickname).await
}
