use super::info_response;
use super::target::Target;

/// A room of a session whose daemon answers on its control socket while the registry holds no record of it.
///
/// A cleaner of old temp files can delete the registry file under a live daemon. Every command that finds a
/// daemon through the registry then misses this one. A new join of the same nickname is refused while it answers.
#[derive(Debug)]
pub(super) struct LostRoom {
    mesh: String,
    nickname: String,
    pid: u32,
}

impl LostRoom {
    /// The rooms whose daemon answers `Info` on its control socket, that no live target serves, and that `owns`
    /// gives to the session by the pid and the owner pid of the daemon. The daemon says who it is, so its state file
    /// can be anywhere.
    pub(super) async fn find(
        live: &[Target],
        owns: impl Fn(u32, Option<u32>) -> bool,
    ) -> Vec<Self> {
        let answers = info_response::live_daemons().await;
        answers
            .into_iter()
            .filter(|info| {
                !live
                    .iter()
                    .any(|target| target.mesh == info.gossip && target.nickname == info.nickname)
            })
            .filter(|info| owns(info.pid, info.owner_pid))
            .map(|info| Self {
                mesh: info.gossip,
                nickname: info.nickname,
                pid: info.pid,
            })
            .collect()
    }
}

/// Turns the report of `session` into an error that names the lost rooms: `ok` becomes false, and the process
/// exits with a non-zero code. The rooms that the report lists stay in it.
pub(super) fn add_lost_rooms(
    report: &mut serde_json::Map<String, serde_json::Value>,
    lost: &[LostRoom],
) {
    let nicknames: Vec<&str> = lost.iter().map(|room| room.nickname.as_str()).collect();
    let error = format!(
        "a room of this session is lost: the daemon of {} answers on its control socket, but its registry file is \
         gone, so no command finds it",
        nicknames.join(", ")
    );
    let hint = "do not join again: a join of this nickname is refused while the daemon answers, and the daemon \
        still serves the room. The daemon writes its registry file again within 10 s: run session again";
    let rooms: Vec<serde_json::Value> = lost
        .iter()
        .map(|room| {
            serde_json::json!({
                "gossip": room.mesh,
                "nickname": room.nickname,
                "pid": room.pid,
            })
        })
        .collect();
    report.insert("ok".into(), false.into());
    report.insert("error".into(), error.into());
    report.insert("reason".into(), "room_lost".into());
    report.insert("hint".into(), hint.into());
    report.insert("lost".into(), rooms.into());
}
