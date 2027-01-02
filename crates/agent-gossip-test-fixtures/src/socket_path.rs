use agent_gossip::FileStem;

use crate::runtime_base;

/// The IPC socket path of daemon `nickname` in `mesh`, the same path the daemon binds.
#[must_use]
pub fn socket_path(mesh: &str, nickname: &str) -> String {
    let folder = runtime_base().join(FileStem::of_mesh(mesh).as_str());
    let file = format!("{}.ipc.sock", FileStem::of_nickname(nickname));
    folder.join(file).display().to_string()
}
