use std::path::Path;

use habilis_network::protocol::{MeshId, Nickname};
use habilis_network::runtime::ipc::daemon_answers;
use habilis_network::runtime::state_file::read_session_entry;

use super::target::Target;

/// The room of a session whose daemon answers on its control socket while the registry holds no record of it.
///
/// A cleaner of old temp files can delete the registry file under a live daemon. Every command that finds a
/// daemon through the registry then misses this one. A new join of the same nickname is refused while it answers.
#[derive(Debug)]
pub(super) struct LostRoom {
    mesh: MeshId,
    nickname: Nickname,
    pid: Option<u32>,
}

impl LostRoom {
    /// The room that the state file of the session names, when no live target serves it and its daemon
    /// answers. `None` when the session has no state file, the file names no room, or a live target serves
    /// the room.
    pub(super) async fn find(base: &Path, state_file: &Path, live: &[Target]) -> Option<Self> {
        let entry = read_session_entry(state_file)?;
        let mesh: MeshId = entry.mesh?.parse().ok()?;
        let nickname: Nickname = entry.nickname?.parse().ok()?;
        let is_listed = live
            .iter()
            .any(|target| target.mesh == mesh.as_str() && target.nickname == nickname.as_str());
        if is_listed || !daemon_answers(base, &mesh, &nickname).await {
            return None;
        }
        Some(Self {
            mesh,
            nickname,
            pid: entry.pid,
        })
    }

    /// The report of `session`: `ok` is false, and the process exits with a non-zero code.
    pub(super) fn to_response(&self) -> String {
        serde_json::json!({
            "ok": false,
            "error": format!(
                "the room of this session is lost: the daemon of {} answers on its control socket, but its registry \
                 file is gone, so no command finds it",
                self.nickname
            ),
            "reason": "room_lost",
            "hint": "do not join again: a join of this nickname is refused while the daemon answers, and the daemon still serves the room",
            "gossip": self.mesh.as_str(),
            "nickname": self.nickname.as_str(),
            "pid": self.pid,
        })
        .to_string()
    }
}
