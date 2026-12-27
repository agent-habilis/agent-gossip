use std::path::Path;

use anyhow::Result;
use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::ipc;
use habilis_network::runtime::ipc::{Addressed, IpcError};
use serde::Serialize;

use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::ipc_frame::{self, Numbered};

/// Send `command` to the daemon of `nickname`, after a read of the number of that daemon. A refusal comes
/// in the form of a reply of the daemon, so a caller shows it as it shows each refusal.
pub(crate) async fn send(command: &IpcCommand, nickname: &Nickname) -> Result<String> {
    if let Some(mesh) = command.mesh_id() {
        let info = InfoAt {
            command: IpcCommand::Info,
            mesh,
        };
        if let Some(refusal) = refusal_of(&request(&crate::runtime_base(), &info, nickname).await?)
        {
            return Ok(ipc::json_error(&refusal));
        }
    }
    send_to_resolved(&crate::runtime_base(), command, nickname).await
}

/// [`send`] to a daemon under `base` whose number the caller judged when it resolved the daemon.
pub(crate) async fn send_to_resolved(
    base: &Path,
    command: &IpcCommand,
    nickname: &Nickname,
) -> Result<String> {
    request(base, &Numbered::new(command), nickname).await
}

/// `info` at the socket of 1 room: [`IpcCommand::Info`] names no room, so it has no socket of its own.
#[derive(Serialize)]
struct InfoAt<'mesh> {
    #[serde(flatten)]
    command: IpcCommand,
    #[serde(skip)]
    mesh: &'mesh MeshId,
}

impl Addressed for InfoAt<'_> {
    fn mesh_id(&self) -> Option<&MeshId> {
        Some(self.mesh)
    }
}

/// What the answer to `info` says against the daemon. A reply that is no `info` answer is not judged: the
/// request of the command reads it again.
fn refusal_of(reply: &str) -> Option<String> {
    let info: serde_json::Value = serde_json::from_str(reply).ok()?;
    if info.get("ok")?.as_bool() != Some(true) {
        return None;
    }
    ipc_frame::refusal_to_use(info.get("ipc").and_then(serde_json::Value::as_u64))
}

/// [`habilis_network::runtime::ipc::send`] with this CLI's remedy appended.
///
/// The engine reports only the fact ([`IpcError::NoDaemon`]) — it has no commands to name
/// — so the "start one with …" half is composed here, beside the commands it
/// names. Rebuilt into a single message rather than an `anyhow` context layer:
/// context prepends, which would invert the fact-then-remedy order the operator
/// reads (and that `--output json`'s stderr contract pins).
async fn request<Command: Serialize + Addressed>(
    base: &Path,
    command: &Command,
    nickname: &Nickname,
) -> Result<String> {
    ipc::send(base, command, nickname).await.map_err(|error| {
        let IpcError::NoDaemon(no_daemon) = error else {
            return anyhow::Error::from(error);
        };
        anyhow::anyhow!(
            "{no_daemon} Start one with `agent-gossip create` or \
                 `agent-gossip join {{hash}} --nickname {nickname}`."
        )
    })
}

#[cfg(test)]
mod tests {
    /// A daemon that stops answers `info` with a refusal of the engine, or closes with no line. Neither one
    /// names a version, so the command must not read "from another version".
    #[test]
    fn only_an_info_answer_is_judged() {
        for reply in [r#"{"ok":false,"error":"server channel closed"}"#, ""] {
            assert_eq!(super::refusal_of(reply), None, "{reply}");
        }
    }

    #[test]
    fn an_info_answer_with_no_pid_is_judged() {
        let reply = r#"{"ok":true,"gossip":"g","name":"n","nickname":"x","peer_count":1}"#;

        assert!(super::refusal_of(reply).is_some(), "{reply}");
    }
}
